//! 缩略图性能基准工具（同口径测量 baseline / after）：
//! 用法：cargo run -p photo-engine --example thumb_bench -- --mode baseline
//!       cargo run -p photo-engine --example thumb_bench -- --mode after
//!
//! 只使用临时目录并在结束后自动清理，不修改工作区或用户数据。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use photo_domain::{ImageFormat, SourceFile};
use photo_engine::thumbnail::ThumbnailCache;
use photo_engine::thumbnail_scheduler::{
    ThumbReadyIndex, ThumbScheduleConfig, ThumbnailScheduler,
};

fn make_temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pt_thumb_bench_{tag}_{}_{}", std::process::id(), nanos));
    std::fs::create_dir_all(&dir).expect("创建临时基准目录失败");
    dir
}

fn generate_test_jpegs(dir: &Path, count: usize, width: u32, height: u32) -> Vec<SourceFile> {
    let template_path = dir.join("template.jpg");
    let img = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            ((x * 13 + y * 5) % 256) as u8,
            ((x * 3 + y * 17) % 256) as u8,
            ((x ^ y) % 256) as u8,
        ])
    });
    img.save(&template_path).expect("写模板 JPEG 失败");
    let bytes = std::fs::read(&template_path).expect("读模板 JPEG 失败");
    let _ = std::fs::remove_file(&template_path);

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let p = dir.join(format!("img_{i:04}.jpg"));
        std::fs::write(&p, &bytes).expect("写测试 JPEG 失败");
        out.push(SourceFile {
            path: p,
            format: ImageFormat::Jpeg,
            file_size: Some(bytes.len() as u64),
        });
    }
    out
}

fn bench_jpeg_throughput(root: &Path) {
    const COUNT: usize = 60;
    const SIZE: u32 = 440;
    let src_dir = root.join("src_throughput");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sources = generate_test_jpegs(&src_dir, COUNT, 2400, 1600);

    // 1) 单线程冷生成
    let cache_1t_dir = root.join("cache_1t");
    let cache_1t = ThumbnailCache::new(cache_1t_dir);
    let t0 = Instant::now();
    for src in &sources {
        cache_1t.get_or_generate(src, SIZE, None).expect("1T 缩略图失败");
    }
    let single_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2) 4 线程冷生成
    let cache_4t_dir = root.join("cache_4t");
    let cache_4t = Arc::new(ThumbnailCache::new(cache_4t_dir));
    let sources = Arc::new(sources);
    let cursor = Arc::new(AtomicUsize::new(0));
    let t1 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let cache = cache_4t.clone();
        let sources = sources.clone();
        let cursor = cursor.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(src) = sources.get(i) else { break };
                cache.get_or_generate(src, SIZE, None).expect("4T 缩略图失败");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let multi_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[指标1 JPEG 440px 冷生成 ({COUNT} 张 2400x1600)] 单线程: {single_ms:.2} ms ({:.2} ms/张) | 4线程: {multi_ms:.2} ms ({:.2} ms/张)",
        single_ms / COUNT as f64,
        multi_ms / COUNT as f64
    );
}

fn bench_cache_probe(root: &Path) {
    const N: usize = 2000;
    let dir = root.join("cache_probe");
    std::fs::create_dir_all(&dir).unwrap();
    let mut paths = Vec::with_capacity(N);
    for i in 0..N {
        let p = dir.join(format!("{i:016x}.jpg"));
        std::fs::write(&p, b"x").unwrap();
        paths.push(p);
    }

    let t0 = Instant::now();
    let mut hits = 0usize;
    for p in &paths {
        if p.exists() {
            hits += 1;
        }
    }
    let stat_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let mut set = std::collections::HashSet::with_capacity(N);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && !name.starts_with('.')
                && name.ends_with(".jpg")
            {
                set.insert(name.to_string());
            }
        }
    }
    let readdir_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[指标2 缓存就绪探测 ({N} 文件)] 逐条 exists(): {stat_ms:.2} ms (hits={hits}) | 单次 read_dir 建索引: {readdir_ms:.2} ms (keys={})",
        set.len()
    );
}

fn bench_remote_viewport_baseline(root: &Path) {
    const TOTAL: usize = 200;
    const TARGET_START: usize = 180;
    const TARGET_END: usize = 188;
    const SIZE: u32 = 440;

    let src_dir = root.join("src_viewport");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sources = Arc::new(generate_test_jpegs(&src_dir, TOTAL, 2400, 1600));
    let cache = Arc::new(ThumbnailCache::new(root.join("cache_viewport_baseline")));

    // 模拟优化前 start_thumb_pipeline：3 workers 按 0..TOTAL FIFO 顺序执行
    let cursor = Arc::new(AtomicUsize::new(0));
    let target_done = Arc::new(AtomicUsize::new(0));
    let target_count = TARGET_END - TARGET_START;
    let target_ready_ms = Arc::new(parking_lot::Mutex::new(None::<f64>));

    let started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..3 {
        let cache = cache.clone();
        let sources = sources.clone();
        let cursor = cursor.clone();
        let target_done = target_done.clone();
        let target_ready_ms = target_ready_ms.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(src) = sources.get(i) else { break };
                cache.get_or_generate(src, SIZE, None).expect("FIFO 生成失败");
                if (TARGET_START..TARGET_END).contains(&i) {
                    let prev = target_done.fetch_add(1, Ordering::AcqRel);
                    if prev + 1 == target_count {
                        let mut guard = target_ready_ms.lock();
                        if guard.is_none() {
                            *guard = Some(started.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let ready_ms = target_ready_ms.lock().unwrap_or(total_ms);
    println!(
        "[指标3 远端视口首出 ({TOTAL} 张冷队列, 目标 {TARGET_START}..{TARGET_END})] FIFO 基线目标全部就绪: {ready_ms:.2} ms (全批: {total_ms:.2} ms)"
    );
}

fn bench_jpeg_throughput_after(root: &Path) {
    const COUNT: usize = 60;
    const SIZE: u32 = 440;
    let src_dir = root.join("src_throughput_after");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sources = generate_test_jpegs(&src_dir, COUNT, 2400, 1600);

    // 1) 单线程冷生成（fast_thumb）
    let cache_1t = ThumbnailCache::new(root.join("cache_1t_after"));
    let t0 = Instant::now();
    for src in &sources {
        cache_1t
            .get_or_generate_fast_thumb(src, SIZE, None)
            .expect("1T fast_thumb 失败");
    }
    let single_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2) 4 线程冷生成（fast_thumb）
    let cache_4t = Arc::new(ThumbnailCache::new(root.join("cache_4t_after")));
    let sources = Arc::new(sources);
    let cursor = Arc::new(AtomicUsize::new(0));
    let t1 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let cache = cache_4t.clone();
        let sources = sources.clone();
        let cursor = cursor.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(src) = sources.get(i) else { break };
                cache
                    .get_or_generate_fast_thumb(src, SIZE, None)
                    .expect("4T fast_thumb 失败");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let multi_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[指标1 JPEG 440px 冷生成 ({COUNT} 张 2400x1600, fast_thumb)] 单线程: {single_ms:.2} ms ({:.2} ms/张) | 4线程: {multi_ms:.2} ms ({:.2} ms/张)",
        single_ms / COUNT as f64,
        multi_ms / COUNT as f64
    );
}

fn bench_cache_probe_after(root: &Path) {
    const N: usize = 2000;
    let dir = root.join("cache_probe_after");
    std::fs::create_dir_all(&dir).unwrap();
    let mut keys = Vec::with_capacity(N);
    for i in 0..N {
        let key = format!("{i:016x}.jpg");
        std::fs::write(dir.join(&key), b"x").unwrap();
        keys.push(key);
    }

    let cache = ThumbnailCache::new(dir.clone());
    let t0 = Instant::now();
    let scanned = cache.scan_existing_keys();
    let scan_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ready_index = ThumbReadyIndex::new(dir);
    let t1 = Instant::now();
    let count = ready_index.hydrate_from_disk(&cache);
    let hydrate_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    let mut hits = 0usize;
    for key in &keys {
        if ready_index.get_ready(key).is_some() {
            hits += 1;
        }
    }
    let lookup_ms = t2.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[指标2 缓存就绪探测 ({N} 文件, ThumbReadyIndex)] scan_existing_keys: {scan_ms:.2} ms (keys={}) | hydrate_from_disk: {hydrate_ms:.2} ms (count={count}) | {N} 次内存 get_ready: {lookup_ms:.2} ms (hits={hits})",
        scanned.len()
    );
}

fn bench_remote_viewport_after(root: &Path) {
    const TOTAL: usize = 200;
    const TARGET_START: usize = 180;
    const TARGET_END: usize = 188;
    const SIZE: u32 = 440;

    let src_dir = root.join("src_viewport_after");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sources = generate_test_jpegs(&src_dir, TOTAL, 2400, 1600);
    let cache_dir = root.join("cache_viewport_after");
    let cache = ThumbnailCache::new(cache_dir.clone());
    let ready_index = ThumbReadyIndex::new(cache_dir);
    let target_keys: Vec<String> = sources[TARGET_START..TARGET_END]
        .iter()
        .map(|s| cache.cache_key(s, SIZE, "std"))
        .collect();

    let started = Instant::now();
    let scheduler = ThumbnailScheduler::start(
        cache,
        ready_index.clone(),
        sources.clone(),
        Arc::new(AtomicBool::new(false)),
        ThumbScheduleConfig {
            thumb_size: SIZE,
            workers: 4,
            read_dimensions: false,
        },
    );
    scheduler.prioritize_viewport(sources[TARGET_START..TARGET_END].to_vec());

    let mut ready_ms: Option<f64> = None;
    loop {
        if ready_ms.is_none()
            && target_keys
                .iter()
                .all(|k| ready_index.get_ready(k).is_some())
        {
            ready_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        }
        let (snap, _) = scheduler.take_progress();
        if snap.finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let ready_ms = ready_ms.unwrap_or(total_ms);
    println!(
        "[指标3 远端视口首出 ({TOTAL} 张冷队列, 目标 {TARGET_START}..{TARGET_END})] 视口抢占目标全部就绪: {ready_ms:.2} ms (全批: {total_ms:.2} ms)"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args
        .windows(2)
        .find(|w| w[0] == "--mode")
        .map(|w| w[1].as_str())
        .unwrap_or("baseline");

    let root = make_temp_root(mode);
    println!("=== thumb_bench mode={mode} ===");
    match mode {
        "baseline" => {
            bench_jpeg_throughput(&root);
            bench_cache_probe(&root);
            bench_remote_viewport_baseline(&root);
        }
        "after" => {
            bench_jpeg_throughput_after(&root);
            bench_cache_probe_after(&root);
            bench_remote_viewport_after(&root);
        }
        other => {
            eprintln!("未知模式: {other} (支持 baseline / after)");
            let _ = std::fs::remove_dir_all(&root);
            std::process::exit(2);
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
