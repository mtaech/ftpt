//! 预览锐度诊断：同一张 RAW 走各条图源，统一缩到显示尺寸后比锐度（拉普拉斯方差 / 平均梯度）。
//! 用法: cargo run --release -p photo-engine --example raw_sharpness_check -- <file.RW2>
//!
//! 判读：显示尺寸下「派生 2560 母版」应与全尺寸接近（说明 fit 预览不糊）；
//! 「网格缩略图 440」是母版未就绪时的占位，明显更糊；
//! 「1:1」两行对比全尺寸直出与 2560 母版放大的细节差距。
use flashraw::{DecodeOptions, Demosaic, FlashRaw, OutputFormat};
use photo_domain::{ImageFormat, SourceFile};
use photo_engine::thumbnail::ThumbnailCache;
use std::path::Path;

fn to_luma(img: &image::RgbImage) -> image::GrayImage {
    image::DynamicImage::ImageRgb8(img.clone()).to_luma8()
}

fn rgba_to_rgb(rgba: &[u8], w: u32, h: u32) -> image::RgbImage {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    image::RgbImage::from_raw(w, h, rgb).unwrap()
}

fn lap_var(g: &image::GrayImage) -> f64 {
    let (w, h) = (g.width() as i32, g.height() as i32);
    let mut vals = Vec::new();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let p = |dx: i32, dy: i32| g.get_pixel((x + dx) as u32, (y + dy) as u32)[0] as f64;
            vals.push(4.0 * p(0, 0) - p(-1, 0) - p(1, 0) - p(0, -1) - p(0, 1));
        }
    }
    let m = vals.iter().sum::<f64>() / vals.len() as f64;
    vals.iter().map(|v| (v - m).powi(2)).sum::<f64>() / vals.len() as f64
}

fn grad(g: &image::GrayImage) -> f64 {
    let (w, h) = (g.width() as i32, g.height() as i32);
    let mut s = 0f64;
    let mut n = 0f64;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let p = |dx: i32, dy: i32| g.get_pixel((x + dx) as u32, (y + dy) as u32)[0] as f64;
            s += ((p(1, 0) - p(-1, 0)).powi(2) + (p(0, 1) - p(0, -1)).powi(2)).sqrt();
            n += 1.0;
        }
    }
    s / n
}

/// 统一缩到显示宽度再比较（同尺寸才有可比性）
fn report(name: &str, rgb: &image::RgbImage) {
    let l = to_luma(rgb);
    let disp = image::imageops::resize(
        &l,
        812,
        (812.0 * l.height() as f64 / l.width() as f64).round() as u32,
        image::imageops::FilterType::Lanczos3,
    );
    println!(
        "{name}: 源 {}x{} → 显示 812x{} | lapVar={:.1} 平均梯度={:.2}",
        rgb.width(),
        rgb.height(),
        disp.height(),
        lap_var(&disp),
        grad(&disp)
    );
}

fn bytes_to_rgb(b: &[u8]) -> image::RgbImage {
    image::load_from_memory(b).unwrap().to_rgb8()
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: raw_sharpness_check <RAW>");
    let source = SourceFile {
        path: path.clone().into(),
        format: ImageFormat::from_extension(
            Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or(""),
        )
        .unwrap_or(ImageFormat::Jpeg),
        file_size: std::fs::metadata(&path).ok().map(|m| m.len()),
    };

    let raw = FlashRaw::open_path(&path).expect("FlashRaw 打开失败");

    // 全尺寸（1:1 口径）
    let frame = raw
        .decode(DecodeOptions {
            demosaic: Demosaic::Auto,
            ..DecodeOptions::new(OutputFormat::Rgba8)
        })
        .unwrap();
    let full = rgba_to_rgb(frame.as_u8().unwrap(), frame.width(), frame.height());
    report("FlashRaw 全尺寸 Auto   ", &full);

    // 相机内嵌 JPEG
    if let Some(prev) = raw.preview() {
        let bytes = raw.preview_bytes(prev).unwrap();
        report("相机内嵌 JPEG          ", &bytes_to_rgb(bytes));
    }

    let cache = ThumbnailCache::new(std::env::temp_dir().join("raw_sharpness_check_cache"));
    report(
        "母版 u32::MAX (Half)   ",
        &bytes_to_rgb(&cache.get_or_generate(&source, u32::MAX, None).unwrap()),
    );
    report(
        "派生母版 2560（预览用） ",
        &bytes_to_rgb(&cache.get_or_generate(&source, 2560, None).unwrap()),
    );
    report(
        "网格缩略图 440（占位）  ",
        &bytes_to_rgb(&cache.get_or_generate(&source, 440, None).unwrap()),
    );

    // 1:1：全尺寸中心裁切 vs 2560 母版放大到自然尺寸后中心裁切
    let crop = |src: &image::RgbImage| {
        let (w, h) = (src.width(), src.height());
        image::imageops::crop_imm(src, (w - 812) / 2, (h - 541) / 2, 812, 541).to_image()
    };
    let l = to_luma(&crop(&full));
    println!(
        "真 1:1 (FlashRaw 全尺寸中心裁切): lapVar={:.1} 平均梯度={:.2}",
        lap_var(&l),
        grad(&l)
    );
    let master2560 = bytes_to_rgb(&cache.get_or_generate(&source, 2560, None).unwrap());
    let up = image::imageops::resize(
        &master2560,
        full.width(),
        full.height(),
        image::imageops::FilterType::Triangle,
    );
    let l = to_luma(&crop(&up));
    println!(
        "2560 母版放大至 1:1 中心裁切    : lapVar={:.1} 平均梯度={:.2}",
        lap_var(&l),
        grad(&l)
    );
}
