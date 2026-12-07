//! 缩略图视口优先调度器与内存就绪索引（GPUI 无关，纯同步多线程）。
//!
//! 职责：
//! 1. `ThumbReadyIndex`：一次 `read_dir` 预热 `.pt/thumbs` 目录，为渲染热路径提供 O(1) 零系统调用的
//!    就绪查询（`get_ready`），并在生成完成/失败时增量维护状态。
//! 2. `ThumbnailScheduler`：后台先执行目录预热（不阻塞主线程），再以受控并发 worker 消费
//!    「高优先级视口队列（可替换） → 低优先级全量队列（FIFO）」，支持合作式取消与增量进度拉取。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::{Condvar, Mutex, RwLock};
use photo_domain::SourceFile;

use crate::thumbnail::{ThumbnailCache, ThumbnailError, jpeg_dimensions, read_jpeg_dimensions};

/// 高优先级视口队列上限：防止极端宽屏或异常调用堆积过多过时请求
const HIGH_QUEUE_CAP: usize = 64;

/// 失败示例保留上限（用于状态栏汇总提示）
const MAX_FAILED_SAMPLES: usize = 3;

/// 内存就绪索引中的单条缩略图记录
#[derive(Debug, Clone)]
pub struct ThumbReadyEntry {
    pub path: PathBuf,
    pub dimensions: Option<(u32, u32)>,
}

struct ReadyIndexInner {
    cache_dir: PathBuf,
    ready: HashMap<String, ThumbReadyEntry>,
    failed: HashSet<String>,
    indexed: bool,
}

/// 缩略图内存就绪索引：渲染热路径 O(1) 查询，避免每帧对每张图做 `Path::exists()` 系统调用
#[derive(Clone)]
pub struct ThumbReadyIndex {
    inner: Arc<RwLock<ReadyIndexInner>>,
}

impl ThumbReadyIndex {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ReadyIndexInner {
                cache_dir,
                ready: HashMap::new(),
                failed: HashSet::new(),
                indexed: false,
            })),
        }
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.inner.read().cache_dir.clone()
    }

    /// 一次 `scan_existing_keys()` 同步磁盘状态到内存索引：
    /// 保留仍在磁盘上的条目（不丢失已读出的 dimensions），移除已被清理的键，标记 `indexed = true`。
    pub fn hydrate_from_disk(&self, cache: &ThumbnailCache) -> usize {
        let disk_keys = cache.scan_existing_keys();
        let mut inner = self.inner.write();
        inner.ready.retain(|k, _| disk_keys.contains(k));
        inner.failed.retain(|k| !disk_keys.contains(k));
        for key in disk_keys {
            inner.ready.entry(key).or_insert_with_key(|k| ThumbReadyEntry {
                path: cache.path_for_key(k),
                dimensions: None,
            });
        }
        inner.indexed = true;
        inner.ready.len()
    }

    /// O(1) 纯内存查询，零系统调用
    pub fn get_ready(&self, key: &str) -> Option<ThumbReadyEntry> {
        self.inner.read().ready.get(key).cloned()
    }

    pub fn mark_ready(&self, key: String, path: PathBuf, dimensions: Option<(u32, u32)>) {
        let mut inner = self.inner.write();
        inner.failed.remove(&key);
        let merged_dims =
            dimensions.or_else(|| inner.ready.get(&key).and_then(|entry| entry.dimensions));
        inner.ready.insert(
            key,
            ThumbReadyEntry {
                path,
                dimensions: merged_dims,
            },
        );
    }

    pub fn mark_failed(&self, key: String) {
        let mut inner = self.inner.write();
        if !inner.ready.contains_key(&key) {
            inner.failed.insert(key);
        }
    }

    pub fn is_failed(&self, key: &str) -> bool {
        self.inner.read().failed.contains(key)
    }

    pub fn is_indexed(&self) -> bool {
        self.inner.read().indexed
    }
}

/// 缩略图调度器配置
#[derive(Debug, Clone, Copy)]
pub struct ThumbScheduleConfig {
    pub thumb_size: u32,
    pub workers: usize,
    pub read_dimensions: bool,
}

/// 推荐并发 worker 数：可移动设备（SD/读卡器）限 2 并发避免随机读抖动，本地盘按核心数 1/3 钳位到 2..=4
pub fn recommended_workers(is_removable: bool) -> usize {
    if is_removable {
        return 2;
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cpus / 3).clamp(2, 4)
}

/// 单张缩略图完成事件（用于导入对话框等需回填路径与尺寸的消费者）
#[derive(Debug, Clone)]
pub struct ThumbCompletion {
    pub key: String,
    pub path: PathBuf,
    pub dimensions: Option<(u32, u32)>,
    pub high_priority: bool,
}

/// 调度器进度快照。
///
/// `high_dirty`、`low_dirty`、`index_hydrated` 为边沿通知标记：
/// 每次 `take_progress()` 读取后重置为 `false`，供 UI 泵决定刷新频率与是否触发重绘。
#[derive(Debug, Clone)]
pub struct ThumbProgressSnapshot {
    pub done: usize,
    pub total: usize,
    pub failed: usize,
    pub failed_samples: Vec<String>,
    pub finished: bool,
    pub high_dirty: bool,
    pub low_dirty: bool,
    pub index_hydrated: bool,
}

struct SchedulerState {
    high_queue: VecDeque<(String, SourceFile)>,
    /// 磁盘已缓存但尚未读出尺寸的后台补读队列（不计入 total/done，避免启动前同步读千张 JPEG 头阻塞首屏）
    dim_jobs: VecDeque<(String, PathBuf)>,
    low_jobs: VecDeque<(String, SourceFile)>,
    initial_keys: HashSet<String>,
    in_flight: HashSet<String>,
    done: usize,
    total: usize,
    failed: usize,
    failed_samples: Vec<String>,
    high_dirty: bool,
    low_dirty: bool,
    index_hydrated: bool,
    finished: bool,
    active_workers: usize,
    completions: Vec<ThumbCompletion>,
}

enum NextJob {
    Generate {
        key: String,
        source: SourceFile,
        high_priority: bool,
    },
    ReadDim {
        key: String,
        path: PathBuf,
        high_priority: bool,
    },
}

struct SchedulerShared {
    cache: ThumbnailCache,
    ready_index: ThumbReadyIndex,
    cancel: Arc<AtomicBool>,
    config: ThumbScheduleConfig,
    state: Mutex<SchedulerState>,
    condvar: Condvar,
}

/// 视口优先的后台缩略图调度器
#[derive(Clone)]
pub struct ThumbnailScheduler {
    shared: Arc<SchedulerShared>,
}

impl ThumbnailScheduler {
    /// 启动后台缩略图调度：
    /// 1. 立即返回，不在调用线程做任何磁盘 IO；
    /// 2. 后台线程先执行 `ready_index.hydrate_from_disk(&cache)` 并过滤已缓存/非图片项；
    /// 3. 如有待生成任务（或预热期间收到了高优视口任务），按 `config.workers` 并发执行；
    ///    若全部已命中缓存则直接标记 `finished = true` 并退出，不留空闲线程。
    pub fn start(
        cache: ThumbnailCache,
        ready_index: ThumbReadyIndex,
        jobs: Vec<SourceFile>,
        cancel: Arc<AtomicBool>,
        config: ThumbScheduleConfig,
    ) -> Self {
        let shared = Arc::new(SchedulerShared {
            cache,
            ready_index,
            cancel,
            config,
            state: Mutex::new(SchedulerState {
                high_queue: VecDeque::new(),
                dim_jobs: VecDeque::new(),
                low_jobs: VecDeque::new(),
                initial_keys: HashSet::new(),
                in_flight: HashSet::new(),
                done: 0,
                total: 0,
                failed: 0,
                failed_samples: Vec::new(),
                high_dirty: false,
                low_dirty: false,
                index_hydrated: false,
                finished: false,
                active_workers: 0,
                completions: Vec::new(),
            }),
            condvar: Condvar::new(),
        });

        let bg = shared.clone();
        let _ = std::thread::Builder::new()
            .name("pt-thumb-sched".into())
            .spawn(move || hydrate_and_run(bg, jobs));

        Self { shared }
    }

    /// 以当前可见视口替换高优先级队列（上限 64 项），快速滚动时自动丢弃中间过时屏幕。
    /// 仅做内存查表，零系统调用；若调度器已完成或已取消则为安全空操作。
    pub fn prioritize_viewport(&self, sources: Vec<SourceFile>) {
        if self.shared.cancel.load(Ordering::Relaxed) {
            return;
        }
        let mut st = self.shared.state.lock();
        if st.finished {
            return;
        }
        let cap = sources.len().min(HIGH_QUEUE_CAP);
        let mut next_high = VecDeque::with_capacity(cap);
        let mut seen = HashSet::with_capacity(cap);
        for source in sources {
            if next_high.len() >= HIGH_QUEUE_CAP {
                break;
            }
            if source.format.is_other() {
                continue;
            }
            let key = self
                .shared
                .cache
                .cache_key(&source, self.shared.config.thumb_size, "std");
            if !seen.insert(key.clone()) {
                continue;
            }
            if self.shared.ready_index.is_failed(&key) || st.in_flight.contains(&key) {
                continue;
            }
            if let Some(entry) = self.shared.ready_index.get_ready(&key) {
                // read_dimensions 模式且尚缺宽高时允许进入高优视口队列按需读头，几毫秒出图
                if !self.shared.config.read_dimensions || entry.dimensions.is_some() {
                    continue;
                }
            }
            next_high.push_back((key, source));
        }
        st.high_queue = next_high;
        self.shared.condvar.notify_all();
    }

    /// 读取最新进度快照并排空自上次调用以来累积的完成事件与脏标记
    pub fn take_progress(&self) -> (ThumbProgressSnapshot, Vec<ThumbCompletion>) {
        let mut st = self.shared.state.lock();
        let snapshot = ThumbProgressSnapshot {
            done: st.done,
            total: st.total,
            failed: st.failed,
            failed_samples: st.failed_samples.clone(),
            finished: st.finished,
            high_dirty: st.high_dirty,
            low_dirty: st.low_dirty,
            index_hydrated: st.index_hydrated,
        };
        st.high_dirty = false;
        st.low_dirty = false;
        st.index_hydrated = false;
        let completions = std::mem::take(&mut st.completions);
        (snapshot, completions)
    }
}

fn hydrate_and_run(shared: Arc<SchedulerShared>, jobs: Vec<SourceFile>) {
    if shared.cancel.load(Ordering::Relaxed) {
        let mut st = shared.state.lock();
        st.finished = true;
        shared.condvar.notify_all();
        return;
    }

    // 1. 后台单次 read_dir 预热磁盘缓存索引
    shared.ready_index.hydrate_from_disk(&shared.cache);

    // 2. 过滤非图片项与已缓存项：
    //    若启用 read_dimensions，不在启动前同步读全量已缓存 JPEG 头（千张会阻塞首屏与高优 worker），
    //    改为立刻标记 index_hydrated，把已缓存且缺尺寸的项投入 dim_jobs 由 worker 并发补读，
    //    同时允许视口通过 prioritize_viewport 抢占读头！
    let mut seen_keys = HashSet::with_capacity(jobs.len());
    let mut remaining_low = VecDeque::new();
    let mut pending_dims = VecDeque::new();
    let mut initial_keys = HashSet::new();
    let mut cached_completions = Vec::new();

    for source in jobs {
        if shared.cancel.load(Ordering::Relaxed) {
            break;
        }
        if source.format.is_other() {
            continue;
        }
        let key = shared
            .cache
            .cache_key(&source, shared.config.thumb_size, "std");
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        if let Some(entry) = shared.ready_index.get_ready(&key) {
            if shared.config.read_dimensions {
                if let Some(dims) = entry.dimensions {
                    cached_completions.push(ThumbCompletion {
                        key,
                        path: entry.path,
                        dimensions: Some(dims),
                        high_priority: false,
                    });
                } else {
                    pending_dims.push_back((key, entry.path));
                }
            }
            continue;
        }
        initial_keys.insert(key.clone());
        remaining_low.push_back((key, source));
    }

    // 3. 写入任务队列并决定是否启动 worker 池
    let worker_count = {
        let mut st = shared.state.lock();
        // 清理预热前已通过 prioritize_viewport 投入但磁盘上已完全就绪（含所需 dimensions）的项
        st.high_queue.retain(|(key, _)| {
            if shared.ready_index.is_failed(key) {
                return false;
            }
            match shared.ready_index.get_ready(key) {
                None => true,
                Some(entry) => shared.config.read_dimensions && entry.dimensions.is_none(),
            }
        });

        st.total = remaining_low.len();
        st.low_jobs = remaining_low;
        st.dim_jobs = pending_dims;
        st.initial_keys = initial_keys;
        if !cached_completions.is_empty() {
            st.completions.extend(cached_completions);
            st.low_dirty = true;
        }
        st.index_hydrated = true;

        if shared.cancel.load(Ordering::Relaxed)
            || (st.low_jobs.is_empty() && st.high_queue.is_empty() && st.dim_jobs.is_empty())
        {
            st.finished = true;
            shared.condvar.notify_all();
            return;
        }

        let workers = shared.config.workers.max(1);
        st.active_workers = workers;
        workers
    };

    // 4. 派生其余 worker，当前预热线程直接复用为 worker-0
    for idx in 1..worker_count {
        let w_shared = shared.clone();
        if std::thread::Builder::new()
            .name(format!("pt-thumb-w{idx}"))
            .spawn(move || worker_loop(w_shared))
            .is_err()
        {
            // 极端情况下派生失败，扣减活跃计数确保 finished 仍能正确收口
            let mut st = shared.state.lock();
            st.active_workers = st.active_workers.saturating_sub(1);
        }
    }

    worker_loop(shared);
}

fn pop_next_job(
    st: &mut SchedulerState,
    ready_index: &ThumbReadyIndex,
    read_dimensions: bool,
) -> Option<NextJob> {
    while let Some((key, source)) = st.high_queue.pop_front() {
        if st.in_flight.contains(&key) || ready_index.is_failed(&key) {
            continue;
        }
        if let Some(entry) = ready_index.get_ready(&key) {
            if read_dimensions && entry.dimensions.is_none() {
                st.in_flight.insert(key.clone());
                return Some(NextJob::ReadDim {
                    key,
                    path: entry.path,
                    high_priority: true,
                });
            }
            continue;
        }
        st.in_flight.insert(key.clone());
        return Some(NextJob::Generate {
            key,
            source,
            high_priority: true,
        });
    }

    while let Some((key, path)) = st.dim_jobs.pop_front() {
        if st.in_flight.contains(&key) {
            continue;
        }
        if ready_index
            .get_ready(&key)
            .is_some_and(|entry| entry.dimensions.is_some())
        {
            continue;
        }
        st.in_flight.insert(key.clone());
        return Some(NextJob::ReadDim {
            key,
            path,
            high_priority: false,
        });
    }

    while let Some((key, source)) = st.low_jobs.pop_front() {
        if st.in_flight.contains(&key) {
            continue;
        }
        if ready_index.get_ready(&key).is_some() || ready_index.is_failed(&key) {
            if st.initial_keys.remove(&key) {
                st.done += 1;
            }
            continue;
        }
        st.in_flight.insert(key.clone());
        return Some(NextJob::Generate {
            key,
            source,
            high_priority: false,
        });
    }

    None
}

fn worker_loop(shared: Arc<SchedulerShared>) {
    loop {
        if shared.cancel.load(Ordering::Relaxed) {
            break;
        }
        let next_job = {
            let mut st = shared.state.lock();
            pop_next_job(&mut st, &shared.ready_index, shared.config.read_dimensions)
        };
        let Some(job) = next_job else {
            break;
        };

        let (key, source, high_priority) = match job {
            NextJob::ReadDim {
                key,
                path,
                high_priority,
            } => {
                let dimensions = read_jpeg_dimensions(&path);
                if dimensions.is_some() {
                    shared
                        .ready_index
                        .mark_ready(key.clone(), path.clone(), dimensions);
                }
                let mut st = shared.state.lock();
                st.in_flight.remove(&key);
                if high_priority {
                    st.high_dirty = true;
                } else {
                    st.low_dirty = true;
                }
                st.completions.push(ThumbCompletion {
                    key,
                    path,
                    dimensions,
                    high_priority,
                });
                continue;
            }
            NextJob::Generate {
                key,
                source,
                high_priority,
            } => (key, source, high_priority),
        };

        let result = shared.cache.get_or_generate_fast_thumb(
            &source,
            shared.config.thumb_size,
            Some(&shared.cancel),
        );

        match result {
            Ok(bytes) => {
                let path = shared.cache.path_for_key(&key);
                let dimensions = if shared.config.read_dimensions {
                    jpeg_dimensions(&bytes)
                } else {
                    None
                };
                shared
                    .ready_index
                    .mark_ready(key.clone(), path.clone(), dimensions);

                let mut st = shared.state.lock();
                st.in_flight.remove(&key);
                if st.initial_keys.remove(&key) {
                    st.done += 1;
                }
                if high_priority {
                    st.high_dirty = true;
                } else {
                    st.low_dirty = true;
                }
                st.completions.push(ThumbCompletion {
                    key,
                    path,
                    dimensions,
                    high_priority,
                });
            }
            Err(ThumbnailError::Cancelled) => {
                let mut st = shared.state.lock();
                st.in_flight.remove(&key);
                break;
            }
            Err(err) => {
                shared.ready_index.mark_failed(key.clone());
                let name = source
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");
                let sample = format!("{name}（{err}）");

                let mut st = shared.state.lock();
                st.in_flight.remove(&key);
                if st.initial_keys.remove(&key) {
                    st.done += 1;
                }
                st.failed += 1;
                if st.failed_samples.len() < MAX_FAILED_SAMPLES {
                    st.failed_samples.push(sample);
                }
                if high_priority {
                    st.high_dirty = true;
                } else {
                    st.low_dirty = true;
                }
            }
        }
    }

    let mut st = shared.state.lock();
    st.active_workers = st.active_workers.saturating_sub(1);
    if st.active_workers == 0 {
        st.finished = true;
        shared.condvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::ImageFormat;
    use std::path::Path;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn create_test_jpegs(dir: &Path, count: usize, width: u32, height: u32) -> Vec<SourceFile> {
        let template_path = dir.join("_template.jpg");
        let img = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([
                ((x * 13 + y * 5) % 256) as u8,
                ((x * 3 + y * 17) % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        img.save(&template_path).unwrap();
        let bytes = std::fs::read(&template_path).unwrap();
        let _ = std::fs::remove_file(&template_path);

        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let p = dir.join(format!("img_{i:04}.jpg"));
            std::fs::write(&p, &bytes).unwrap();
            out.push(SourceFile {
                path: p,
                format: ImageFormat::Jpeg,
                file_size: Some(bytes.len() as u64),
            });
        }
        out
    }

    fn drain_until_finished(
        scheduler: &ThumbnailScheduler,
        timeout: Duration,
    ) -> (ThumbProgressSnapshot, Vec<ThumbCompletion>) {
        let deadline = Instant::now() + timeout;
        let mut all_completions = Vec::new();
        loop {
            let (snap, comps) = scheduler.take_progress();
            all_completions.extend(comps);
            if snap.finished {
                return (snap, all_completions);
            }
            assert!(
                Instant::now() < deadline,
                "调度器在 {:?} 内未完成 (done={}/{}, failed={})",
                timeout,
                snap.done,
                snap.total,
                snap.failed
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn test_scheduler_viewport_preempts_fifo_queue() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let sources = create_test_jpegs(src_dir.path(), 60, 800, 600);
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));

        let target_keys: HashSet<String> = sources[50..54]
            .iter()
            .map(|s| cache.cache_key(s, 440, "std"))
            .collect();

        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            sources.clone(),
            cancel,
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 1,
                read_dimensions: false,
            },
        );
        scheduler.prioritize_viewport(sources[50..54].to_vec());

        let (snap, completions) = drain_until_finished(&scheduler, Duration::from_secs(30));
        assert!(snap.finished);
        assert_eq!(snap.total, 60);
        assert_eq!(snap.done, 60);
        assert_eq!(snap.failed, 0);
        assert!(ready.is_indexed());

        let mut target_positions = Vec::new();
        for (idx, comp) in completions.iter().enumerate() {
            if target_keys.contains(&comp.key) {
                assert!(comp.high_priority, "视口抢占项应标记 high_priority");
                target_positions.push(idx);
            }
        }
        assert_eq!(target_positions.len(), 4);
        let max_target_pos = *target_positions.iter().max().unwrap();
        assert!(
            max_target_pos < 10,
            "远端视口项 50..54 应抢占 FIFO 队列在前 10 个内完成，实际位置: {target_positions:?}"
        );
    }

    #[test]
    fn test_scheduler_fast_scroll_replaces_stale_viewport() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let sources = create_test_jpegs(src_dir.path(), 60, 800, 600);
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));

        let stale_keys: HashSet<String> = sources[20..28]
            .iter()
            .map(|s| cache.cache_key(s, 440, "std"))
            .collect();
        let final_keys: HashSet<String> = sources[50..54]
            .iter()
            .map(|s| cache.cache_key(s, 440, "std"))
            .collect();

        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            sources.clone(),
            cancel,
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 1,
                read_dimensions: false,
            },
        );
        // 快速连续滚动：先指向 20..28，随即被 50..54 替换
        scheduler.prioritize_viewport(sources[20..28].to_vec());
        scheduler.prioritize_viewport(sources[50..54].to_vec());

        let (snap, completions) = drain_until_finished(&scheduler, Duration::from_secs(30));
        assert_eq!(snap.total, 60);
        assert_eq!(snap.done, 60);
        assert_eq!(snap.failed, 0);

        let final_max_pos = completions
            .iter()
            .enumerate()
            .filter(|(_, c)| final_keys.contains(&c.key))
            .map(|(i, _)| i)
            .max()
            .unwrap();
        let stale_max_pos = completions
            .iter()
            .enumerate()
            .filter(|(_, c)| stale_keys.contains(&c.key))
            .map(|(i, _)| i)
            .max()
            .unwrap();

        assert!(
            final_max_pos < 10,
            "最终视口 50..54 应在前 10 个内完成，实际 max_pos={final_max_pos}"
        );
        assert!(
            final_max_pos < stale_max_pos,
            "最终视口 ({final_max_pos}) 应早于过时视口 ({stale_max_pos}) 完成"
        );
    }

    #[test]
    fn test_scheduler_deduplicates_inflight_and_skips_cached() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let sources = create_test_jpegs(src_dir.path(), 10, 400, 300);
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());

        // 预先生成前 4 张磁盘缓存
        for src in &sources[0..4] {
            cache.get_or_generate_fast_thumb(src, 440, None).unwrap();
        }

        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));

        // 混入重复任务
        let mut jobs = sources.clone();
        jobs.extend_from_slice(&sources[4..7]);

        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            jobs,
            cancel,
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 2,
                read_dimensions: true,
            },
        );
        // 视口里混入已缓存(0..4) + 未缓存重复(4..8)
        let mut vp = sources[0..8].to_vec();
        vp.extend_from_slice(&sources[4..6]);
        scheduler.prioritize_viewport(vp);

        let (snap, completions) = drain_until_finished(&scheduler, Duration::from_secs(15));
        assert!(snap.finished);
        assert_eq!(snap.total, 6, "已缓存的 4 张与重复项不应计入待生成总数");
        assert_eq!(snap.done, 6);
        assert_eq!(snap.failed, 0);

        // 所有 10 张都应有唯一一次完成事件且带有效尺寸
        let mut seen = HashSet::new();
        for comp in &completions {
            assert!(
                seen.insert(comp.key.clone()),
                "同一缓存键不得重复产出完成事件: {}",
                comp.key
            );
            assert!(
                comp.dimensions.is_some(),
                "read_dimensions=true 时每张图都应带尺寸（含已缓存项）"
            );
        }
        assert_eq!(seen.len(), 10);

        for src in &sources {
            let key = cache.cache_key(src, 440, "std");
            let entry = ready.get_ready(&key).expect("所有项均应就绪");
            assert_eq!(entry.dimensions, Some((400, 300)));
        }
    }

    #[test]
    fn test_scheduler_viewport_preempts_cached_dimension_reads() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let sources = create_test_jpegs(src_dir.path(), 40, 400, 300);
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());

        // 预先落盘全部 40 张缓存，但 ready_index 尚未有 dimensions
        for src in &sources {
            cache.get_or_generate_fast_thumb(src, 440, None).unwrap();
        }
        let target_keys: HashSet<String> = sources[36..40]
            .iter()
            .map(|s| cache.cache_key(s, 440, "std"))
            .collect();

        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));
        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            sources.clone(),
            cancel,
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 1,
                read_dimensions: true,
            },
        );
        scheduler.prioritize_viewport(sources[36..40].to_vec());

        let (snap, completions) = drain_until_finished(&scheduler, Duration::from_secs(10));
        assert!(snap.finished);
        assert_eq!(snap.total, 0, "全部已缓存时待生成总数应为 0");
        assert_eq!(completions.len(), 40);
        assert!(completions.iter().all(|c| c.dimensions == Some((400, 300))));
        let max_target_pos = completions
            .iter()
            .enumerate()
            .filter(|(_, c)| target_keys.contains(&c.key))
            .map(|(i, _)| i)
            .max()
            .unwrap();
        assert!(
            max_target_pos < 10,
            "视口已缓存项读头应抢占靠前完成，实际 max_target_pos={max_target_pos}"
        );
    }

    #[test]
    fn test_scheduler_cancel_stops_promptly_and_not_counted_as_failure() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let sources = create_test_jpegs(src_dir.path(), 80, 1200, 800);
        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));

        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            sources.clone(),
            cancel.clone(),
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 2,
                read_dimensions: false,
            },
        );

        std::thread::sleep(Duration::from_millis(5));
        let cancel_at = Instant::now();
        cancel.store(true, Ordering::Relaxed);

        let (snap, _comps) = drain_until_finished(&scheduler, Duration::from_secs(5));
        let stop_elapsed = cancel_at.elapsed();

        assert!(snap.finished);
        assert_eq!(snap.failed, 0, "取消任务不得计入失败");
        assert!(snap.failed_samples.is_empty());
        assert!(
            stop_elapsed < Duration::from_secs(2),
            "取消后应尽快停止，实际耗时 {:?}",
            stop_elapsed
        );
        for src in &sources {
            let key = cache.cache_key(src, 440, "std");
            assert!(!ready.is_failed(&key), "取消的键不得被标为 failed");
        }
    }

    #[test]
    fn test_scheduler_empty_file_marked_failed_and_finishes() {
        let src_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let mut sources = create_test_jpegs(src_dir.path(), 3, 200, 150);

        let empty1 = src_dir.path().join("empty_known.jpg");
        std::fs::write(&empty1, b"").unwrap();
        sources.push(SourceFile {
            path: empty1.clone(),
            format: ImageFormat::Jpeg,
            file_size: Some(0),
        });

        let empty2 = src_dir.path().join("empty_unknown.jpg");
        std::fs::write(&empty2, b"").unwrap();
        sources.push(SourceFile {
            path: empty2.clone(),
            format: ImageFormat::Jpeg,
            file_size: None,
        });

        // 非图片文件应被跳过，不计入 total 也不计入 failed
        let video = src_dir.path().join("clip.mp4");
        std::fs::write(&video, b"not-a-video").unwrap();
        sources.push(SourceFile {
            path: video,
            format: ImageFormat::Other,
            file_size: Some(11),
        });

        let cache = ThumbnailCache::new(cache_dir.path().to_path_buf());
        let ready = ThumbReadyIndex::new(cache_dir.path().to_path_buf());
        let cancel = Arc::new(AtomicBool::new(false));

        let scheduler = ThumbnailScheduler::start(
            cache.clone(),
            ready.clone(),
            sources.clone(),
            cancel,
            ThumbScheduleConfig {
                thumb_size: 440,
                workers: 2,
                read_dimensions: false,
            },
        );

        let (snap, _comps) = drain_until_finished(&scheduler, Duration::from_secs(10));
        assert!(snap.finished);
        assert_eq!(snap.total, 5);
        assert_eq!(snap.done, 5);
        assert_eq!(snap.failed, 2);
        assert_eq!(snap.failed_samples.len(), 2);
        assert!(
            snap.failed_samples
                .iter()
                .all(|s| s.contains('（') && s.contains('）')),
            "失败示例格式应为 \"{{name}}（{{e}}）\"，实际: {:?}",
            snap.failed_samples
        );

        for valid in &sources[0..3] {
            let key = cache.cache_key(valid, 440, "std");
            assert!(ready.get_ready(&key).is_some());
            assert!(!ready.is_failed(&key));
        }
        for empty in &sources[3..5] {
            let key = cache.cache_key(empty, 440, "std");
            assert!(ready.get_ready(&key).is_none());
            assert!(ready.is_failed(&key));
        }
    }
}
