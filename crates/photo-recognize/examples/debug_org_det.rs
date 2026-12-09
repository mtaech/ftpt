//! org_det.onnx 输出布局探针（临时调试工具）。
//!
//! 用法：cargo run -p photo-recognize --example debug_org_det -- <图片路径> [models_dir]
//!
//! 使用与生产管线一致的 640×640 等比 LetterBox 预处理，打印输出张量形状与高分候选
//! （自动识别 YOLOv8s-OIV7 `[1, 605, N]` 与旧版 YOLOE `[1, N, 38]`）。

use std::path::{Path, PathBuf};

use image::{DynamicImage, GenericImageView};
use ort::value::Tensor;

const SIZE: usize = 640;
const PAD: f32 = 114.0 / 255.0;

fn build_letterbox_input(img: &DynamicImage) -> (Vec<f32>, f32, f32, f32, f32) {
    let (w, h) = img.dimensions();
    let scale = (SIZE as f32 / w.max(1) as f32).min(SIZE as f32 / h.max(1) as f32);
    let nw = ((w as f32 * scale).round() as u32).clamp(1, SIZE as u32);
    let nh = ((h as f32 * scale).round() as u32).clamp(1, SIZE as u32);
    let px = (SIZE as u32 - nw) / 2;
    let py = (SIZE as u32 - nh) / 2;
    let rgb = img
        .resize_exact(nw, nh, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let plane = SIZE * SIZE;
    let mut out = vec![PAD; 3 * plane];
    let raw = rgb.as_raw();
    for y in 0..nh as usize {
        let dst_row = (py as usize + y) * SIZE + px as usize;
        let src_row = y * nw as usize * 3;
        for x in 0..nw as usize {
            let s = src_row + x * 3;
            let d = dst_row + x;
            out[d] = raw[s] as f32 / 255.0;
            out[plane + d] = raw[s + 1] as f32 / 255.0;
            out[2 * plane + d] = raw[s + 2] as f32 / 255.0;
        }
    }
    (out, px as f32, py as f32, nw as f32, nh as f32)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(image_path) = args.next() else {
        eprintln!("用法: debug_org_det <图片路径> [models_dir]");
        std::process::exit(2);
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().unwrap().parent().unwrap();
    let models_dir = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("models"));
    let model = models_dir.join("org_det.onnx");

    let img = image::open(&image_path).expect("图片解码失败");
    let env = ort::init()
        .with_name("debug_org_det")
        .build()
        .expect("ORT 环境初始化失败");
    let mut session = ort::session::Session::builder(&env)
        .unwrap()
        .commit_from_file(&model)
        .expect("org_det.onnx 加载失败");
    let (data, px, py, nw, nh) = build_letterbox_input(&img);
    let tensor =
        Tensor::<f32>::from_array(([1usize, 3, SIZE, SIZE], data.into_boxed_slice())).unwrap();
    let outputs = session.run(ort::inputs![tensor]).expect("推理失败");
    println!("输出个数: {}", outputs.len());

    let (shape, flat) = outputs[0].try_extract_tensor::<f32>().unwrap();
    println!("输出[0] shape={shape:?} len={}", flat.len());

    if shape.len() == 3 && shape[1] >= 605 {
        let ch = shape[1] as usize;
        let anchors = shape[2] as usize;
        let mut hits: Vec<(f32, usize, [f32; 4])> = Vec::new();
        for c in 4..ch {
            let row = &flat[c * anchors..(c + 1) * anchors];
            for (i, &score) in row.iter().enumerate() {
                if score >= 0.20 {
                    let cx = flat[i];
                    let cy = flat[anchors + i];
                    let bw = flat[2 * anchors + i];
                    let bh = flat[3 * anchors + i];
                    let nx1 = ((cx - bw * 0.5 - px) / nw).clamp(0.0, 1.0);
                    let ny1 = ((cy - bh * 0.5 - py) / nh).clamp(0.0, 1.0);
                    let nx2 = ((cx + bw * 0.5 - px) / nw).clamp(0.0, 1.0);
                    let ny2 = ((cy + bh * 0.5 - py) / nh).clamp(0.0, 1.0);
                    hits.push((score, c - 4, [nx1, ny1, nx2, ny2]));
                }
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0));
        println!("OIV7 原始高分 anchor（>=0.20，前 20 条，共 {} 条）：", hits.len());
        for (score, cls, b) in hits.into_iter().take(20) {
            println!(
                "  conf={score:.3} oiv7_cls={cls:>3} box=[{:.3}, {:.3}, {:.3}, {:.3}]",
                b[0], b[1], b[2], b[3]
            );
        }
    } else if shape.len() == 3 && shape[2] == 38 {
        let rows = shape[1] as usize;
        let cols = shape[2] as usize;
        println!("旧版 YOLOE 输出（conf > 0.05）：");
        for r in 0..rows {
            let conf = flat[r * cols + 4];
            if conf <= 0.05 {
                continue;
            }
            let cls = flat[r * cols + 5] as i32;
            println!(
                "  row {r:>3} conf={conf:.3} cls={cls} box_px=[{:.1}, {:.1}, {:.1}, {:.1}]",
                flat[r * cols],
                flat[r * cols + 1],
                flat[r * cols + 2],
                flat[r * cols + 3]
            );
        }
    }
}
