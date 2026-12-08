//! BirdTrace-FastViT-MA36-10K 专职鸟类分类后端（可选资产）。
//!
//! 当 `models/birdtrace.onnx` 与 `data/taxon/birdtrace_map.json` 同时存在时由 [`crate::Recognizer`]
//! 自动启用，仅承接经检测器确认（或 BioCLIP 验证为鸟纲）的鸟类主体框；缺失时优雅降级全走 BioCLIP 2。
//!
//! ## 推理契约（严格对齐上游 `warden123/BirdTrace-FastViT-MA36-10K`）
//! - 输入 `image`: `float32 [1, 3, 384, 384]`（NCHW RGB，`[0.0, 1.0]`；
//!   **ONNX 图已内嵌 ImageNet mean/std 归一化，禁止外部二次归一化**）
//! - 裁切：必须采用**以鸟为中心、带真实背景的正方形裁剪**（`DEFAULT_SQUARE_PAD_SCALE = 1.30`），
//!   避免矩形压扁破坏鸟体比例导致掉点与高置信误判
//! - 输出 `visual_logits`: `float32 [1, 10480]`（raw logits，无 softmax/地理先验）
//! - 地理先验与过滤：
//!   - 始终屏蔽 4 个杂交种条目（`hybrid == true`）
//!   - 全国模式（`region == ""`）：对非中国分布鸟种施加温和软惩罚（`-NON_CHINA_LOGIT_PENALTY`），
//!     既压制非洲/美洲相似种对国内鸟种小图的干扰，又允许清晰拍摄的境外/动物园/迷鸟胜出
//!   - 省级过滤模式（`region != ""`）：与 BioCLIP 2 同口径，基于 `bird_regions.json` 硬过滤外省鸟种
//!     （仅限中国鸟；无地区记录的中国鸟按盲区放行）

use std::collections::HashMap;
use std::path::Path;

use image::{DynamicImage, GenericImageView, Rgb, RgbImage, imageops::FilterType};
use ort::session::Session;
use ort::value::Tensor;
use photo_domain::{BBox, CnLevel, RecognitionFailureStage, TaxonCandidate, TaxonMatch};
use serde::Deserialize;

use crate::RecognizeError;
use crate::catalog::CatalogDb;
use crate::classifier::{Classified, Classifier};

/// 专职鸟类分类模型文件名（可选，CC BY-NC 4.0）
pub const MODEL_FILE: &str = "birdtrace.onnx";

/// 离线鸟种类别映射表文件名（位于 `data/taxon/`，由 `scripts/build_birdtrace_map.py` 生成）
pub const MAP_FILE: &str = "birdtrace_map.json";

/// 省级鸟种分布文件名（与 BioCLIP 共用 `data/taxon/bird_regions.json`）
const REGION_JSON: &str = "bird_regions.json";

/// BirdTrace 输入边长（384×384 正方形）
pub const INPUT_SIZE: usize = 384;

/// 保留的 Top-K 数量（Top-1 + 4 候选 = 5）
const TOPK: usize = 5;

/// 正方形裁切边长相对主体长边的外扩倍率（以鸟为中心、保留真实背景）
pub const DEFAULT_SQUARE_PAD_SCALE: f32 = 1.30;

/// 全国模式下对非中国分布鸟种的 logit 软惩罚：
/// 实测能消除小图麻雀被非洲/北美相似种（logit 差 0.7–2.3）干扰的问题，
/// 同时清晰拍摄的境外/动物园/迷鸟（logit 差常 >10）仍可正常胜出。
pub const NON_CHINA_LOGIT_PENALTY: f32 = 4.0;

/// 当正方形裁切边长超出源图短边时的居中补边灰度（与检测 LetterBox 一致）
const PAD_GRAY: Rgb<u8> = Rgb([114, 114, 114]);

/// `birdtrace_map.json` 单条类别映射
#[derive(Debug, Clone, Deserialize)]
pub struct BirdTraceEntry {
    pub latin: String,
    #[serde(default)]
    pub en: String,
    #[serde(default)]
    pub cn: String,
    #[serde(default)]
    pub cn_level: String,
    #[serde(default)]
    pub ranks: Vec<String>,
    #[serde(default)]
    pub in_china: bool,
    #[serde(default)]
    pub region_key: Option<String>,
    #[serde(default)]
    pub hybrid: bool,
}

impl BirdTraceEntry {
    fn parsed_cn_level(&self) -> CnLevel {
        if self.cn.is_empty() {
            return CnLevel::Missing;
        }
        match self.cn_level.as_str() {
            "species" => CnLevel::Species,
            "genus" => CnLevel::Genus,
            "family" => CnLevel::Family,
            _ => CnLevel::Species,
        }
    }
}

/// BirdTrace 离线类别映射资产
#[derive(Debug, Clone, Deserialize)]
pub struct BirdTraceMap {
    pub schema: u32,
    pub model: String,
    pub num_classes: usize,
    pub entries: Vec<Option<BirdTraceEntry>>,
}

impl BirdTraceMap {
    /// 从 `birdtrace_map.json` 加载并校验 schema 与类别数一致性。
    pub fn load(path: &Path) -> Result<Self, RecognizeError> {
        let bytes = std::fs::read(path)?;
        let map: Self = serde_json::from_slice(&bytes)?;
        if map.schema != 1 {
            return Err(RecognizeError::ModelLoad(format!(
                "BirdTrace 映射表 schema 版本不受支持: {}（期望 1，路径 {}）",
                map.schema,
                path.display()
            )));
        }
        if map.entries.len() != map.num_classes || map.num_classes == 0 {
            return Err(RecognizeError::ModelLoad(format!(
                "BirdTrace 映射表长度与 num_classes 不一致: entries={} vs num_classes={}（{}）",
                map.entries.len(),
                map.num_classes,
                path.display()
            )));
        }
        Ok(map)
    }

    pub fn class_count(&self) -> usize {
        self.num_classes
    }
}

/// BirdTrace 地区过滤状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BirdTraceRegionMode {
    /// 全国（不过滤具体省）：屏蔽杂交种 + 对非中国鸟施加软先验惩罚
    National,
    /// 省级过滤：仅保留目标省有记录（或无地区数据的盲区中国鸟），屏蔽外省与境外鸟
    Province {
        allowed: Vec<bool>,
        active_classes: usize,
    },
}

/// 根据省份名与 `bird_regions.json` 构建 BirdTrace 地区策略。
///
/// 与 BioCLIP 2 的 `build_region_filter` 同口径：
/// - `region` 为空或 `bird_regions` 为空 → `National`
/// - 非中国鸟与杂交种 → 省级模式下排除
/// - 中国鸟在 `bird_regions` 中查不到记录（先查 `latin`，再查 `region_key`）→ 盲区放行
/// - 查到记录且目标省记录数 ≥ 1 → 允许；否则排除
/// - 若掩码有效类数为 0 → 回落 `National`（不给空候选）
pub fn build_birdtrace_region_mode(
    region: &str,
    map: &BirdTraceMap,
    bird_regions: &HashMap<String, HashMap<String, u32>>,
) -> BirdTraceRegionMode {
    let trimmed = region.trim();
    if trimmed.is_empty() || bird_regions.is_empty() {
        return BirdTraceRegionMode::National;
    }

    let mut allowed = Vec::with_capacity(map.entries.len());
    let mut active_classes = 0usize;
    for entry_opt in &map.entries {
        let keep = match entry_opt {
            None => false,
            Some(entry) if entry.hybrid || !entry.in_china => false,
            Some(entry) => {
                let provinces = bird_regions.get(&entry.latin).or_else(|| {
                    entry
                        .region_key
                        .as_deref()
                        .and_then(|k| bird_regions.get(k))
                });
                match provinces {
                    None => true, // 数据盲区放行
                    Some(map_prov) => map_prov.get(trimmed).copied().unwrap_or(0) >= 1,
                }
            }
        };
        if keep {
            active_classes += 1;
        }
        allowed.push(keep);
    }

    if active_classes == 0 {
        BirdTraceRegionMode::National
    } else {
        BirdTraceRegionMode::Province {
            allowed,
            active_classes,
        }
    }
}

/// BirdTrace-FastViT-MA36-10K 分类后端。
pub struct BirdTraceClassifier {
    session: Session,
    map: BirdTraceMap,
    bird_regions: HashMap<String, HashMap<String, u32>>,
    region_name: String,
    region_mode: BirdTraceRegionMode,
    /// 若未来用户替换为重导出的动态 batch ONNX（第 0 维非静态 1），可走单次批推；
    /// 官方 `model.onnx` 为静态 `[1, 3, 384, 384]`，固定逐框推理。
    supports_dynamic_batch: bool,
}

impl BirdTraceClassifier {
    /// 从已加载的 ONNX Session 与 `taxon_dir`（含 `birdtrace_map.json` 与可选 `bird_regions.json`）装配。
    pub fn with_region(
        session: Session,
        taxon_dir: &Path,
        region: &str,
    ) -> Result<Self, RecognizeError> {
        let map = BirdTraceMap::load(&taxon_dir.join(MAP_FILE))?;
        let bird_regions = load_bird_regions(&taxon_dir.join(REGION_JSON));
        let supports_dynamic_batch = session
            .inputs()
            .first()
            .and_then(|inp| inp.dtype().tensor_shape())
            .and_then(|shape| shape.first().copied())
            .is_some_and(|dim0| dim0 < 0);

        let mut this = Self {
            session,
            map,
            bird_regions,
            region_name: String::new(),
            region_mode: BirdTraceRegionMode::National,
            supports_dynamic_batch,
        };
        if !region.trim().is_empty() {
            this.set_region(region);
        }
        Ok(this)
    }

    pub fn class_count(&self) -> usize {
        self.map.class_count()
    }

    /// 原地热切换地区过滤（<1ms）。
    pub fn set_region(&mut self, region: &str) -> bool {
        let trimmed = region.trim();
        if self.region_name == trimmed {
            return self.region_filter_active();
        }
        self.region_mode = build_birdtrace_region_mode(trimmed, &self.map, &self.bird_regions);
        self.region_name = trimmed.to_string();
        match &self.region_mode {
            BirdTraceRegionMode::Province { active_classes, .. } => tracing::info!(
                "[BirdTrace] 省级鸟种过滤生效：{}，允许 {}/{} 类",
                trimmed,
                active_classes,
                self.map.class_count()
            ),
            BirdTraceRegionMode::National if !trimmed.is_empty() => tracing::info!(
                "[BirdTrace] 地区 {} 无可用省级过滤数据，回退全国软先验模式",
                trimmed
            ),
            BirdTraceRegionMode::National => {
                tracing::info!("[BirdTrace] 地区过滤已关闭（全国软先验模式）")
            }
        }
        self.region_filter_active()
    }

    pub fn region_filter_active(&self) -> bool {
        matches!(self.region_mode, BirdTraceRegionMode::Province { .. })
    }

    fn run_single(&mut self, img: &DynamicImage, bbox: BBox) -> Result<Vec<f32>, RecognizeError> {
        let mut data = Vec::with_capacity(3 * INPUT_SIZE * INPUT_SIZE);
        preprocess_square_into(img, bbox, DEFAULT_SQUARE_PAD_SCALE, &mut data);
        let input = Tensor::from_array(([1usize, 3, INPUT_SIZE, INPUT_SIZE], data.into_boxed_slice()))?;
        let outputs = self.session.run(ort::inputs![input])?;
        if outputs.len() == 0 {
            return Err(RecognizeError::ClassificationOutputEmpty);
        }
        let (_shape, flat) = outputs[0].try_extract_tensor::<f32>()?;
        if flat.len() != self.map.num_classes {
            return Err(RecognizeError::ModelLoad(format!(
                "BirdTrace 输出维度应为 {}，实际 {}",
                self.map.num_classes,
                flat.len()
            )));
        }
        Ok(flat.to_vec())
    }

    fn run_batch(
        &mut self,
        img: &DynamicImage,
        bboxes: &[BBox],
    ) -> Result<Vec<Vec<f32>>, RecognizeError> {
        let n = bboxes.len();
        let mut data = Vec::with_capacity(n * 3 * INPUT_SIZE * INPUT_SIZE);
        for &bbox in bboxes {
            preprocess_square_into(img, bbox, DEFAULT_SQUARE_PAD_SCALE, &mut data);
        }
        let input = Tensor::from_array(([n, 3, INPUT_SIZE, INPUT_SIZE], data.into_boxed_slice()))?;
        let outputs = self.session.run(ort::inputs![input])?;
        if outputs.len() == 0 {
            return Err(RecognizeError::ClassificationOutputEmpty);
        }
        let (_shape, flat) = outputs[0].try_extract_tensor::<f32>()?;
        let expected = n * self.map.num_classes;
        if flat.len() != expected {
            return Err(RecognizeError::ModelLoad(format!(
                "BirdTrace 批量输出长度应为 {expected} ({n}×{})，实际 {}",
                self.map.num_classes,
                flat.len()
            )));
        }
        Ok(flat
            .chunks_exact(self.map.num_classes)
            .map(|c| c.to_vec())
            .collect())
    }

    fn logits_to_classified(
        &self,
        catalog: &CatalogDb,
        logits: &[f32],
    ) -> Result<Classified, RecognizeError> {
        let ranked = rank_logits(logits, &self.map, &self.region_mode, TOPK);
        let &(top_prob, top_idx) = ranked
            .first()
            .ok_or(RecognizeError::ClassificationOutputEmpty)?;
        let taxon = self.build_taxon(catalog, top_idx as usize);
        let candidates = ranked
            .iter()
            .skip(1)
            .map(|&(prob, idx)| TaxonCandidate {
                class_index: idx,
                confidence: prob,
                taxon: self.build_taxon(catalog, idx as usize),
            })
            .collect();
        let failure = if taxon.is_some() {
            RecognitionFailureStage::None
        } else {
            RecognitionFailureStage::Mapping
        };
        Ok(Classified {
            taxon,
            class_index: Some(top_idx),
            confidence: Some(top_prob),
            candidates,
            failure,
        })
    }

    fn build_taxon(&self, catalog: &CatalogDb, idx: usize) -> Option<TaxonMatch> {
        let entry = self.map.entries.get(idx)?.as_ref()?;
        let mut taxon = TaxonMatch {
            taxon_id: None,
            cn_name: entry.cn.clone(),
            latin_name: entry.latin.clone(),
            cn_level: entry.parsed_cn_level(),
            ranks: entry.ranks.clone(),
        };
        let from_catalog = catalog.resolve_latin(&entry.latin).or_else(|| {
            entry
                .region_key
                .as_deref()
                .and_then(|k| catalog.resolve_latin(k))
        });
        if let Some(cat) = from_catalog {
            taxon.taxon_id = cat.taxon_id;
            if taxon.cn_name.is_empty() && !cat.cn_name.is_empty() {
                taxon.cn_name = cat.cn_name;
                taxon.cn_level = CnLevel::Species;
            }
        }
        Some(taxon)
    }
}

impl Classifier for BirdTraceClassifier {
    fn classify(
        &mut self,
        catalog: &CatalogDb,
        img: &DynamicImage,
        bbox: BBox,
    ) -> Result<Classified, RecognizeError> {
        let logits = self.run_single(img, bbox)?;
        self.logits_to_classified(catalog, &logits)
    }

    fn classify_batch(
        &mut self,
        catalog: &CatalogDb,
        img: &DynamicImage,
        bboxes: &[BBox],
    ) -> Vec<Result<Classified, RecognizeError>> {
        if bboxes.is_empty() {
            return Vec::new();
        }
        if bboxes.len() > 1 && self.supports_dynamic_batch {
            match self.run_batch(img, bboxes) {
                Ok(rows) => {
                    return rows
                        .iter()
                        .map(|logits| self.logits_to_classified(catalog, logits))
                        .collect();
                }
                Err(e) => {
                    tracing::warn!(
                        "[BirdTrace] 批量推理 (batch={}) 失败，回退逐框推理: {e}",
                        bboxes.len()
                    );
                }
            }
        }
        bboxes
            .iter()
            .map(|&bbox| self.classify(catalog, img, bbox))
            .collect()
    }

    fn backend(&self) -> &'static str {
        "birdtrace"
    }

    fn asset_version(&self) -> Option<String> {
        Some(format!("birdtrace:{}", self.map.num_classes))
    }

    fn region_filter_active(&self) -> bool {
        BirdTraceClassifier::region_filter_active(self)
    }

    fn set_region(&mut self, region: &str) -> bool {
        BirdTraceClassifier::set_region(self, region)
    }
}

fn load_bird_regions(path: &Path) -> HashMap<String, HashMap<String, u32>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::warn!("[BirdTrace] {} 解析失败，省级过滤关闭: {e}", path.display());
            HashMap::new()
        }),
        Err(_) => HashMap::new(),
    }
}

/// 计算以鸟为中心、带真实背景的正方形裁片，并缩放到 `INPUT_SIZE × INPUT_SIZE`（384×384）。
///
/// - `side = max(bw_px, bh_px) * pad_scale`；
/// - 当 `side <= min(img_w, img_h)` 时，把正方形平移钳制到图像边界内（100% 真实背景、零拉伸变形）；
/// - 当 `side > min(img_w, img_h)` 时（如整图或贴满短边的大鸟），用 114 中性灰居中补成正方形后再缩放。
pub fn crop_square_context(img: &DynamicImage, bbox: BBox, pad_scale: f32) -> RgbImage {
    let (orig_w, orig_h) = img.dimensions();
    let w = orig_w.max(1);
    let h = orig_h.max(1);
    let x1 = bbox.x1.min(bbox.x2).clamp(0.0, 1.0) * w as f32;
    let y1 = bbox.y1.min(bbox.y2).clamp(0.0, 1.0) * h as f32;
    let x2 = bbox.x2.max(bbox.x1).clamp(0.0, 1.0) * w as f32;
    let y2 = bbox.y2.max(bbox.y1).clamp(0.0, 1.0) * h as f32;

    let scale = if pad_scale.is_finite() {
        pad_scale.max(1.0)
    } else {
        DEFAULT_SQUARE_PAD_SCALE
    };
    let cx = (x1 + x2) * 0.5;
    let cy = (y1 + y2) * 0.5;
    let side = ((x2 - x1).max(y2 - y1) * scale).max(1.0);
    let min_dim = w.min(h) as f32;

    let square_crop: RgbImage = if side <= min_dim {
        let side_u = (side.round() as u32).clamp(1, w.min(h));
        let max_x = (w - side_u) as f32;
        let max_y = (h - side_u) as f32;
        let sx = (cx - side_u as f32 * 0.5).clamp(0.0, max_x).round() as u32;
        let sy = (cy - side_u as f32 * 0.5).clamp(0.0, max_y).round() as u32;
        img.crop_imm(sx, sy, side_u, side_u).to_rgb8()
    } else {
        let canvas_side = (side.round() as u32).clamp(1, w.max(h).saturating_mul(2));
        let sx = (cx - canvas_side as f32 * 0.5).round() as i64;
        let sy = (cy - canvas_side as f32 * 0.5).round() as i64;
        let ix1 = sx.max(0).min(w as i64) as u32;
        let iy1 = sy.max(0).min(h as i64) as u32;
        let ix2 = (sx + canvas_side as i64).max(0).min(w as i64) as u32;
        let iy2 = (sy + canvas_side as i64).max(0).min(h as i64) as u32;

        let mut canvas = RgbImage::from_pixel(canvas_side, canvas_side, PAD_GRAY);
        if ix2 > ix1 && iy2 > iy1 {
            let sub = img.crop_imm(ix1, iy1, ix2 - ix1, iy2 - iy1).to_rgb8();
            let dst_x = (ix1 as i64 - sx).max(0) as u32;
            let dst_y = (iy1 as i64 - sy).max(0) as u32;
            image::imageops::overlay(&mut canvas, &sub, dst_x as i64, dst_y as i64);
        }
        canvas
    };

    image::imageops::resize(
        &square_crop,
        INPUT_SIZE as u32,
        INPUT_SIZE as u32,
        FilterType::CatmullRom,
    )
}

/// 正方形背景裁切 → 384×384 → RGB `[0.0, 1.0]` NCHW 追加到 `out`（不做 mean/std，ONNX 已内嵌）。
fn preprocess_square_into(img: &DynamicImage, bbox: BBox, pad_scale: f32, out: &mut Vec<f32>) {
    let resized = crop_square_context(img, bbox, pad_scale);
    let plane = INPUT_SIZE * INPUT_SIZE;
    let base = out.len();
    out.resize(base + 3 * plane, 0.0);
    for (i, px) in resized.pixels().enumerate() {
        out[base + i] = px[0] as f32 / 255.0;
        out[base + plane + i] = px[1] as f32 / 255.0;
        out[base + 2 * plane + i] = px[2] as f32 / 255.0;
    }
}

/// 对 BirdTrace raw logits 做地理先验/省级掩码 + 数值稳定 softmax，返回 Top-K `(概率 0–100, class_index)` 降序。
pub fn rank_logits(
    logits: &[f32],
    map: &BirdTraceMap,
    region_mode: &BirdTraceRegionMode,
    topk: usize,
) -> Vec<(f32, u32)> {
    if topk == 0 || logits.is_empty() {
        return Vec::new();
    }
    let len = logits.len().min(map.entries.len());

    // 第一遍：按策略调整有效类别 logit，找最大值以保证 softmax 数值稳定
    let mut adjusted: Vec<(u32, f64)> = Vec::with_capacity(len);
    let mut max_val = f64::NEG_INFINITY;

    for i in 0..len {
        let raw = logits[i];
        if !raw.is_finite() {
            continue;
        }
        let Some(entry) = map.entries[i].as_ref() else {
            continue;
        };
        if entry.hybrid {
            continue;
        }
        let adj = match region_mode {
            BirdTraceRegionMode::National => {
                if entry.in_china {
                    raw as f64
                } else {
                    raw as f64 - NON_CHINA_LOGIT_PENALTY as f64
                }
            }
            BirdTraceRegionMode::Province { allowed, .. } => {
                if !allowed.get(i).copied().unwrap_or(false) {
                    continue;
                }
                raw as f64
            }
        };
        if adj > max_val {
            max_val = adj;
        }
        adjusted.push((i as u32, adj));
    }

    if adjusted.is_empty() || !max_val.is_finite() {
        return Vec::new();
    }

    // 第二遍：softmax 归一化 + 取 Top-K
    let mut denom = 0.0f64;
    for &(_, val) in &adjusted {
        denom += (val - max_val).exp();
    }
    if denom <= 0.0 || !denom.is_finite() {
        return Vec::new();
    }

    let k = topk.min(adjusted.len());
    adjusted.select_nth_unstable_by(k - 1, |a, b| {
        b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0))
    });
    let top = &mut adjusted[..k];
    top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    top.iter()
        .map(|&(idx, val)| {
            let prob = ((val - max_val).exp() / denom * 100.0) as f32;
            (prob, idx)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(
        latin: &str,
        cn: &str,
        in_china: bool,
        region_key: Option<&str>,
        hybrid: bool,
    ) -> Option<BirdTraceEntry> {
        Some(BirdTraceEntry {
            latin: latin.to_string(),
            en: latin.to_string(),
            cn: cn.to_string(),
            cn_level: if cn.is_empty() {
                "missing".to_string()
            } else {
                "species".to_string()
            },
            ranks: vec![
                "Animalia".into(),
                "Chordata".into(),
                "Aves".into(),
                "Passeriformes".into(),
                "Passeridae".into(),
                latin.split_whitespace().next().unwrap_or("").into(),
                latin.split_whitespace().nth(1).unwrap_or("").into(),
            ],
            in_china,
            region_key: region_key.map(str::to_string),
            hybrid,
        })
    }

    fn sample_map() -> BirdTraceMap {
        BirdTraceMap {
            schema: 1,
            model: "test".into(),
            num_classes: 5,
            entries: vec![
                sample_entry("Passer montanus", "麻雀", true, None, false),
                sample_entry("Passer eminibey", "", false, None, false), // 非洲鸟
                sample_entry("Anser anser", "灰雁", true, None, false),
                sample_entry("Anser anser x cygnoides", "", false, None, true), // 杂交种
                sample_entry("Astur gentilis", "苍鹰", true, Some("Accipiter gentilis"), false),
            ],
        }
    }

    #[test]
    fn test_rank_logits_skips_hybrids_and_applies_soft_china_prior() {
        let map = sample_map();
        // 非洲鸟 logit 比国内麻雀高 0.76，杂交种比灰雁高 5.0
        let logits = [-37.21_f32, -36.45, -50.0, -45.0, -60.0];
        let ranked = rank_logits(&logits, &map, &BirdTraceRegionMode::National, 3);
        assert_eq!(ranked.len(), 3);
        // 麻雀应翻盘第一；杂交种（idx=3）绝不能出现
        assert_eq!(ranked[0].1, 0, "全国软先验应压过微弱领先的非洲相似种");
        assert!(ranked[0].0 > 90.0, "麻雀归一化概率应显著领先: {}", ranked[0].0);
        assert!(ranked.iter().all(|&(_, idx)| idx != 3), "杂交种必须被过滤");

        // 但若是一张极其清晰的境外/动物园鸟（logit 领先 15.0），软惩罚 -4.0 后仍可胜出
        let exotic_logits = [-50.0_f32, -35.0, -60.0, -30.0, -60.0];
        let exotic_ranked = rank_logits(&exotic_logits, &map, &BirdTraceRegionMode::National, 2);
        assert_eq!(exotic_ranked[0].1, 1, "清晰的境外/动物园鸟不应被硬先验误杀");
        assert!(exotic_ranked[0].0 > 99.0);
    }

    #[test]
    fn test_region_mode_uses_region_key_and_blind_spot_passthrough() {
        let map = sample_map();
        let mut regions: HashMap<String, HashMap<String, u32>> = HashMap::new();
        // 麻雀在浙江省有记录；灰雁只在黑龙江省有记录；苍鹰用老属名 Accipiter gentilis 记在浙江省
        regions.insert(
            "Passer montanus".into(),
            HashMap::from([("浙江省".into(), 500)]),
        );
        regions.insert(
            "Anser anser".into(),
            HashMap::from([("黑龙江省".into(), 100)]),
        );
        regions.insert(
            "Accipiter gentilis".into(),
            HashMap::from([("浙江省".into(), 12)]),
        );

        let mode = build_birdtrace_region_mode("浙江省", &map, &regions);
        match &mode {
            BirdTraceRegionMode::Province {
                allowed,
                active_classes,
            } => {
                assert_eq!(*active_classes, 2);
                assert!(allowed[0], "麻雀应在浙江允许");
                assert!(!allowed[1], "非中国鸟应在省级模式排除");
                assert!(!allowed[2], "灰雁在浙江无记录应排除");
                assert!(!allowed[3], "杂交种应排除");
                assert!(allowed[4], "苍鹰应通过 region_key=Accipiter gentilis 命中浙江");
            }
            BirdTraceRegionMode::National => panic!("浙江省应激活省级过滤"),
        }

        // 即使灰雁 logit 最高，在浙江模式下也必须被掩码排除
        let logits = [-40.0_f32, -10.0, -5.0, -1.0, -42.0];
        let ranked = rank_logits(&logits, &map, &mode, 5);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].1, 0);
        assert_eq!(ranked[1].1, 4);
    }

    #[test]
    fn test_crop_square_context_stays_square_and_shifts_inside_bounds() {
        // 1000x600 图，贴左上角的扁长鸟框：side < min_dim(600)，应贴边平移无灰边
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(1000, 600, Rgb([20, 120, 220])));
        let bbox = BBox::new(0.0, 0.0, 0.2, 0.1);
        let cropped = crop_square_context(&img, bbox, DEFAULT_SQUARE_PAD_SCALE);
        assert_eq!(cropped.dimensions(), (INPUT_SIZE as u32, INPUT_SIZE as u32));
        // 所有像素都应是原图色（未触发灰边补齐）
        assert_eq!(cropped.get_pixel(0, 0), &Rgb([20, 120, 220]));

        // 整图非正方形 1000x400：side > min_dim(400)，应上下用 PAD_GRAY 补成正方形，不压扁
        let wide = DynamicImage::ImageRgb8(RgbImage::from_pixel(1000, 400, Rgb([200, 10, 10])));
        let padded = crop_square_context(&wide, BBox::full(), 1.0);
        assert_eq!(padded.dimensions(), (INPUT_SIZE as u32, INPUT_SIZE as u32));
        assert_eq!(padded.get_pixel(INPUT_SIZE as u32 / 2, 2), &PAD_GRAY);
        assert_eq!(
            padded.get_pixel(INPUT_SIZE as u32 / 2, INPUT_SIZE as u32 / 2),
            &Rgb([200, 10, 10])
        );
    }

    #[test]
    fn test_preprocess_range_is_unit_interval_without_double_norm() {
        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(400, 400, Rgb([255, 0, 128])));
        let mut out = Vec::new();
        preprocess_square_into(&img, BBox::full(), 1.0, &mut out);
        let plane = INPUT_SIZE * INPUT_SIZE;
        assert_eq!(out.len(), 3 * plane);
        assert!((out[0] - 1.0).abs() < 1e-4, "R 通道应为 1.0，不得二次归一化");
        assert!(out[plane].abs() < 1e-4, "G 通道应为 0.0");
        assert!((out[2 * plane] - 128.0 / 255.0).abs() < 1e-3, "B 通道应为 128/255");
    }
}
