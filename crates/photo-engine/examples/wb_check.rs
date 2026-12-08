//! 对比 RAW 两条解码路径的白平衡：内嵌 JPEG vs FlashRaw 完整解码（AsShot vs Daylight）。
//! 输出各自的 R/G、B/G 通道比（尺度无关，直接反映白平衡差异）。
//! 用法: cargo run -p photo-engine --example wb_check -- <file.RW2>

use flashraw::{DecodeOptions, Demosaic, FlashRaw, OutputFormat, WhiteBalanceMode};

fn channel_ratio_rgb(data: &[u8], channels: usize) -> (f64, f64) {
    let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
    for px in data.chunks_exact(channels) {
        r += px[0] as u64;
        g += px[1] as u64;
        b += px[2] as u64;
    }
    let g = g.max(1) as f64;
    (r as f64 / g, b as f64 / g)
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: wb_check <raw file>");

    // 基准 0：同名片对 JPG（机内直出，用户认知的正确白平衡）
    let pair = std::path::Path::new(&path).with_extension("JPG");
    let pair = if pair.exists() {
        pair
    } else {
        std::path::Path::new(&path).with_extension("jpg")
    };
    if pair.exists() {
        let img = image::open(&pair).unwrap().to_rgb8();
        let (rg, bg) = channel_ratio_rgb(&img, 3);
        println!("片对 JPG:   {}x{}  R/G={rg:.4} B/G={bg:.4}", img.width(), img.height());
    }

    let raw = FlashRaw::open_path(&path).expect("FlashRaw 打开失败");

    // 路径 1：内嵌 JPEG（相机机内渲染，白平衡基准）
    if let Some(prev) = raw.preview() {
        if let Ok(jpeg) = raw.preview_bytes(prev) {
            let img = image::load_from_memory(jpeg).unwrap().to_rgb8();
            let (rg, bg) = channel_ratio_rgb(&img, 3);
            println!("内嵌 JPEG:  {}x{}  R/G={rg:.4} B/G={bg:.4}", img.width(), img.height());
        }
    } else {
        println!("无内嵌 JPEG 预览");
    }

    // 路径 2：FlashRaw HalfSize（相机白平衡 AsShot + Tone::Standard）
    let opts_as_shot = DecodeOptions {
        demosaic: Demosaic::HalfSize,
        white_balance: WhiteBalanceMode::AsShot,
        ..DecodeOptions::new(OutputFormat::Rgba8)
    };
    match raw.decode(opts_as_shot) {
        Ok(frame) => {
            let (rg, bg) = channel_ratio_rgb(frame.as_u8().unwrap(), 4);
            println!(
                "FlashRaw AsShot:   {}x{}  R/G={rg:.4} B/G={bg:.4} ({:.1}ms)",
                frame.width(),
                frame.height(),
                frame.stats().total_ms
            );
        }
        Err(e) => println!("FlashRaw AsShot 解码失败: {e}"),
    }

    // 路径 3：A/B 对照 —— Daylight WB
    let opts_daylight = DecodeOptions {
        demosaic: Demosaic::HalfSize,
        white_balance: WhiteBalanceMode::Daylight,
        ..DecodeOptions::new(OutputFormat::Rgba8)
    };
    match raw.decode(opts_daylight) {
        Ok(frame) => {
            let (rg, bg) = channel_ratio_rgb(frame.as_u8().unwrap(), 4);
            println!(
                "FlashRaw Daylight: {}x{}  R/G={rg:.4} B/G={bg:.4}",
                frame.width(),
                frame.height()
            );
        }
        Err(e) => println!("FlashRaw Daylight 解码失败: {e}"),
    }

    // 路径 4：应用实际路径 —— ThumbnailCache
    let cache_dir = std::env::args().nth(2).unwrap_or_else(|| ".wb_check_cache".into());
    let cache = photo_engine::thumbnail::ThumbnailCache::new(cache_dir.into());
    let source = photo_domain::SourceFile {
        path: path.clone().into(),
        format: photo_domain::ImageFormat::from_extension(
            std::path::Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or(""),
        )
        .unwrap_or(photo_domain::ImageFormat::Jpeg),
        file_size: std::fs::metadata(&path).ok().map(|m| m.len()),
    };
    match cache.get_or_generate(&source, 1600, None) {
        Ok(bytes) => {
            let img = image::load_from_memory(&bytes).unwrap().to_rgb8();
            let (rg, bg) = channel_ratio_rgb(&img, 3);
            println!("磁盘缓存路径: {}x{}  R/G={rg:.4} B/G={bg:.4}", img.width(), img.height());
        }
        Err(e) => println!("磁盘缓存路径失败: {e}"),
    }
}
