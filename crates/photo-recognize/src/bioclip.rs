//! BioCLIP 2 后端：图像塔（int8 ONNX）→ 余弦检索预先算好的文本 embedding → 物种。
//!
//! **标签本身就是学名**，不需要类别号→名录的映射表：覆盖 85 万类群，
//! 本地名录只用来补中文名与名录主键（taxon_id）。
//!
//! 资产布局（`data_root()/models` 与 `data_root()/data/taxon`，随包分发）：
//!
//! ```text
//! models/bioclip2_model_int8.onnx        图像塔：image [B,3,224,224] f32 → image_features [B,768]（未归一化）
//! data/taxon/txt_emb_bioclip-2.npy       [768, K] <f4 C 序，列已 L2 归一化（名录子集，见 build_taxon_pack.py）
//! data/taxon/txt_emb_bioclip-2.json      [[七级路径, 常用名], ...]，与 npy 列一一对应
//! data/taxon/zh_names.json              {拉丁名(种/属/科): 中文名}
//! data/taxon/VERSION                    资产版本（记进结果诊断）
//! ```
//!
//! 预处理按 pybioclip 对 TreeOfLife 系列的做法：**直接 squash 到 224×224**（不保持长宽比、
//! 不中心裁剪）+ Lanczos3 + CLIP 归一化。

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use image::{DynamicImage, GenericImageView, RgbImage, imageops::FilterType};
use ort::session::Session;
use ort::value::Tensor;
use photo_domain::{BBox, CnLevel, RecognitionFailureStage, TaxonCandidate, TaxonMatch};

use crate::RecognizeError;
use crate::catalog::CatalogDb;
use crate::classifier::{Classified, Classifier};

/// 图像塔输入边长
const SZ: usize = 224;
/// 图像塔输出维度
pub(crate) const DIM: usize = 768;
/// 保留的 top-k
const TOPK: usize = 5;
/// 文本类分块，控制中间分数矩阵大小
const CLASS_CHUNK: usize = 32768;

/// open_clip_config.json 的 preprocess_cfg（CLIP 归一化，不是 ImageNet）
const MEAN: [f32; 3] = [0.48145466, 0.4578275, 0.40821073];
const STD: [f32; 3] = [0.26862954, 0.26130258, 0.27577711];

/// 模型文件名与资产文件名（与 bioclip_demo 的名录子集包同名，换目录即可用）
pub const MODEL_FILE: &str = "bioclip2_model_int8.onnx";
const EMB_NPY: &str = "txt_emb_bioclip-2.npy";
const EMB_JSON: &str = "txt_emb_bioclip-2.json";
const ZH_JSON: &str = "zh_names.json";
const VERSION_FILE: &str = "VERSION";
/// 省级分布（可选资产：缺省 = 地区过滤关闭）
const REGION_JSON: &str = "bird_regions.json";

/// 名录子集资产（embedding 矩阵 + 标签 + 中文名）。
pub struct BioClipAssets {
    dim: usize,
    cols: usize,
    /// [dim, cols] 行优先；列已 L2 归一化
    emb: Vec<f32>,
    /// 每条 = (七级分类路径, 常用名)
    labels: Vec<(Vec<String>, String)>,
    /// 拉丁名（种/属/科）→ 中文名
    zh: HashMap<String, String>,
    version: Option<String>,
    /// 鸟种 → {省份: 出现记录数}（GBIF 中国坐标记录聚合；缺省 = 空，地区过滤关闭）
    bird_regions: HashMap<String, HashMap<String, u32>>,
}

impl BioClipAssets {
    /// 从资产目录加载。缺 npy/json 属系统级错误（模型不可用），中文名与 VERSION 可选。
    pub fn load(taxon_dir: &Path) -> Result<Self, RecognizeError> {
        let npy = taxon_dir.join(EMB_NPY);
        let json = taxon_dir.join(EMB_JSON);
        if !npy.exists() || !json.exists() {
            return Err(RecognizeError::ModelLoad(format!(
                "BioCLIP 资产缺失: {} 或 {}（跑一次 bioclip_demo/data/build_taxon_pack.py 生成名录子集包）",
                npy.display(),
                json.display()
            )));
        }
        let (dim, cols, emb) = load_npy(&npy)?;
        if dim != DIM {
            return Err(RecognizeError::ModelLoad(format!(
                "文本 embedding 维度应为 {DIM}，实际 {dim}（{}）",
                npy.display()
            )));
        }
        let labels: Vec<(Vec<String>, String)> = serde_json::from_slice(&std::fs::read(&json)?)?;
        if labels.len() != cols {
            return Err(RecognizeError::ModelLoad(format!(
                "标签数与 npy 列数不一致: {} vs {cols}（{}）",
                labels.len(),
                json.display()
            )));
        }
        let zh = match std::fs::read(taxon_dir.join(ZH_JSON)) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) => {
                tracing::warn!("没有 {}，中文名会留空: {e}", taxon_dir.join(ZH_JSON).display());
                HashMap::new()
            }
        };
        let version = parse_version(&taxon_dir.join(VERSION_FILE));
        // 省级分布是可选资产：缺失或解析失败都只关掉地区过滤，不影响识别
        let bird_regions = match std::fs::read(taxon_dir.join(REGION_JSON)) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(map) => map,
                Err(e) => {
                    tracing::warn!(
                        "{} 解析失败，地区过滤关闭: {e}",
                        taxon_dir.join(REGION_JSON).display()
                    );
                    HashMap::new()
                }
            },
            Err(_) => {
                tracing::info!(
                    "没有 {}，地区过滤关闭（识别候选为中国包全量）",
                    taxon_dir.join(REGION_JSON).display()
                );
                HashMap::new()
            }
        };
        Ok(Self { dim, cols, emb, labels, zh, version, bird_regions })
    }

    /// 标签总数（枚举类数，诊断用）
    pub fn label_count(&self) -> usize {
        self.cols
    }
}

/// 省级行政区名称（与 `build_bird_regions.py` 用的 Aliyun DataV 区划一致），
/// 设置面板下拉与地区过滤取值共用。空串 = 全国（不过滤）。
pub const CHINA_PROVINCES: &[&str] = &[
    "北京市", "天津市", "河北省", "山西省", "内蒙古自治区", "辽宁省", "吉林省",
    "黑龙江省", "上海市", "江苏省", "浙江省", "安徽省", "福建省", "江西省",
    "山东省", "河南省", "湖北省", "湖南省", "广东省", "广西壮族自治区", "海南省",
    "重庆市", "四川省", "贵州省", "云南省", "西藏自治区", "陕西省", "甘肃省",
    "青海省", "宁夏回族自治区", "新疆维吾尔自治区", "台湾省", "香港特别行政区",
    "澳门特别行政区",
];

/// 地区过滤：轻量布尔掩码（长度 = `full_cols`，约 91KB），替代整矩阵子集拷贝（省 ~272MB）。
///
/// `rank()` 直接在原始 `assets.emb` 上做 `sgemm`，仅在 top-k 筛选内层跳过 `!allowed[col]`：
/// 零额外矩阵内存、原始列号天然不变、切换地区 <1ms 原地生效。
///
/// 允许规则（对每个标签列）：
/// - 空地区（全国）→ 无过滤（`None`）
/// - 非鸟标签（`path[2] != "Aves"`）→ 恒允许
/// - 鸟种在 `bird_regions` 里**没有任何中国记录** → 放行（数据盲区不当证据）
/// - 鸟种有数据且目标省记录数 ≥ 1 → 允许
/// - 其余（有数据但目标省无记录）→ 排除
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionFilter {
    /// 允许列掩码（长度 = 原始矩阵列数，`true` = 允许参与 top-k）
    pub allowed: Vec<bool>,
    /// 允许参与检索的列数
    active_cols: usize,
}

impl RegionFilter {
    pub fn active_cols(&self) -> usize {
        self.active_cols
    }
}

/// 纯逻辑：地区 → 轻量列掩码（可单测，不需模型或 embedding 矩阵）。
///
/// 无列被排除（含「地区数据缺失/全盲区」）或全被排除时返回 `None` ——
/// 回落无过滤路径，不给空候选。
pub fn build_region_filter(
    region: &str,
    labels: &[(Vec<String>, String)],
    bird_regions: &HashMap<String, HashMap<String, u32>>,
) -> Option<RegionFilter> {
    let region = region.trim();
    if region.is_empty() {
        return None;
    }
    let full_cols = labels.len();
    let mut allowed = Vec::with_capacity(full_cols);
    let mut active_cols = 0usize;
    for (path, _common) in labels {
        let is_bird = path.get(2).is_some_and(|c| c == "Aves");
        let keep = if !is_bird {
            true
        } else {
            let sci = species_of(path);
            match bird_regions.get(&sci) {
                None => true, // 无中国记录 = 数据盲区，放行
                Some(provinces) => provinces.get(region).copied().unwrap_or(0) >= 1,
            }
        };
        if keep {
            active_cols += 1;
        }
        allowed.push(keep);
    }
    // 全允许 → 过滤无意义；全排除 → 宁可不过滤也不给空候选
    if active_cols == full_cols || active_cols == 0 {
        return None;
    }
    Some(RegionFilter {
        allowed,
        active_cols,
    })
}

/// 从 VERSION（build_taxon_pack.py 写出的 JSON）里抠一个短版本串。
/// 读不到就返回 None —— 只影响诊断，不影响识别。
fn parse_version(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let match_rule = v.get("match")?.as_str()?;
    let labels = v.get("labels")?.as_u64()?;
    Some(format!("{match_rule}:{labels}"))
}

/// BioCLIP 后端：图像塔推理 + 余弦检索 + 名录补充。
pub struct BioClipClassifier {
    session: Session,
    assets: BioClipAssets,
    /// 当前配置的地区名（已 trim；空串 = 全国），用于 `set_region` 幂等短路
    region_name: String,
    /// 地区过滤轻量掩码（None = 全国/无过滤），支持 <1ms 原地热切换
    region: Option<RegionFilter>,
}

impl BioClipClassifier {
    pub fn new(session: Session, assets: BioClipAssets) -> Self {
        Self {
            session,
            assets,
            region_name: String::new(),
            region: None,
        }
    }

    /// 带地区过滤的装配。`region_name` 为空串 = 全国（不过滤）。
    pub fn with_region(session: Session, assets: BioClipAssets, region_name: &str) -> Self {
        let mut this = Self::new(session, assets);
        if !region_name.trim().is_empty() {
            this.set_region(region_name);
        }
        this
    }

    /// 原地热切换地区过滤（空串切回全国 = `None`），无需重载 ONNX Session 或 npy。
    ///
    /// 返回切换后地区过滤是否处于激活状态（与 [`Self::region_filter_active`] 一致）。
    /// 重复传入相同地区名时直接短路返回，零分配零日志噪音。
    pub fn set_region(&mut self, region: &str) -> bool {
        let trimmed = region.trim();
        if self.region_name == trimmed {
            return self.region.is_some();
        }
        self.region =
            build_region_filter(trimmed, &self.assets.labels, &self.assets.bird_regions);
        self.region_name = trimmed.to_string();
        match &self.region {
            Some(f) => tracing::info!(
                "地区过滤生效：{}，允许 {}/{} 列",
                trimmed,
                f.active_cols(),
                self.assets.cols
            ),
            None if !trimmed.is_empty() => tracing::info!(
                "地区 {} 无过滤数据（缺 bird_regions.json 或全为数据盲区），识别候选为中国包全量",
                trimmed
            ),
            None => tracing::info!("地区过滤已关闭（全国）"),
        }
        self.region.is_some()
    }

    /// 当前是否启用了地区过滤（诊断/冒烟用）
    pub fn region_filter_active(&self) -> bool {
        self.region.is_some()
    }
}

impl Classifier for BioClipClassifier {
    fn classify(
        &mut self,
        catalog: &CatalogDb,
        img: &DynamicImage,
        bbox: BBox,
    ) -> Result<Classified, RecognizeError> {
        let mut results = self.classify_batch(catalog, img, &[bbox]);
        results
            .pop()
            .unwrap_or(Err(RecognizeError::ClassificationOutputEmpty))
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
        let embedded = self.embed_batch(img, bboxes);
        let mut ok_indices = Vec::with_capacity(bboxes.len());
        let mut feats_all = Vec::with_capacity(bboxes.len() * DIM);
        let mut out: Vec<Option<Result<Classified, RecognizeError>>> =
            (0..bboxes.len()).map(|_| None).collect();

        for (i, res) in embedded.into_iter().enumerate() {
            match res {
                Ok(feat) => {
                    ok_indices.push(i);
                    feats_all.extend_from_slice(&feat);
                }
                Err(e) => {
                    out[i] = Some(Err(e));
                }
            }
        }

        if !ok_indices.is_empty() {
            let allowed = self.region.as_ref().map(|f| f.allowed.as_slice());
            let ranked = rank(
                &feats_all,
                &self.assets.emb,
                self.assets.dim,
                self.assets.cols,
                TOPK,
                allowed,
            );
            for (slot, scores) in ok_indices.into_iter().zip(ranked.into_iter()) {
                out[slot] = Some(self.scores_to_classified(catalog, &scores));
            }
        }

        out.into_iter()
            .map(|item| item.unwrap_or(Err(RecognizeError::ClassificationOutputEmpty)))
            .collect()
    }

    fn backend(&self) -> &'static str {
        "bioclip"
    }

    fn asset_version(&self) -> Option<String> {
        self.assets.version.clone()
    }

    fn region_filter_active(&self) -> bool {
        self.region.is_some()
    }

    fn set_region(&mut self, region: &str) -> bool {
        BioClipClassifier::set_region(self, region)
    }
}

impl BioClipClassifier {
    /// 批量裁切 → squash 224 → CLIP 归一化 → 图像塔 → 逐行 L2 归一化。
    ///
    /// 实测 `bioclip2_model_int8.onnx` 支持动态 batch `[N, 3, 224, 224]`（B=3 预热后 450ms
    /// vs 3×B=1 472ms，单框与批量特征余弦相似度 ≥0.996），优先单次批量 `session.run`；
    /// 若批量推理发生异常，安全回退到逐框 `embed()`，确保单框异常不拖垮同一张图里的其余主体。
    fn embed_batch(
        &mut self,
        img: &DynamicImage,
        bboxes: &[BBox],
    ) -> Vec<Result<Vec<f32>, RecognizeError>> {
        let n = bboxes.len();
        if n == 0 {
            return Vec::new();
        }
        if n == 1 {
            return vec![self.embed(img, bboxes[0])];
        }

        let single_len = 3 * SZ * SZ;
        let mut batch_data = Vec::with_capacity(n * single_len);
        for &bbox in bboxes {
            preprocess_into(img, bbox, &mut batch_data);
        }

        match self.run_embed_batch(n, batch_data) {
            Ok(rows) => rows.into_iter().map(Ok).collect(),
            Err(e) => {
                tracing::warn!("[识别] BioCLIP 批量推理 (batch={n}) 失败，回退逐框推理: {e}");
                bboxes.iter().map(|&bbox| self.embed(img, bbox)).collect()
            }
        }
    }

    fn run_embed_batch(
        &mut self,
        batch_size: usize,
        batch_data: Vec<f32>,
    ) -> Result<Vec<Vec<f32>>, RecognizeError> {
        let input = Tensor::from_array(([batch_size, 3, SZ, SZ], batch_data.into_boxed_slice()))?;
        let outputs = self.session.run(ort::inputs![input])?;
        if outputs.len() == 0 {
            return Err(RecognizeError::ClassificationOutputEmpty);
        }
        let (_shape, flat) = outputs[0].try_extract_tensor::<f32>()?;
        let expected = batch_size * DIM;
        if flat.len() != expected {
            return Err(RecognizeError::ModelLoad(format!(
                "图像塔批量输出长度应为 {expected} ({batch_size}×{DIM})，实际 {}",
                flat.len()
            )));
        }
        Ok(flat
            .chunks_exact(DIM)
            .map(l2_normalize)
            .collect())
    }

    /// 裁切 → squash 224 → CLIP 归一化 → 图像塔 → L2 归一化（单框路径）
    fn embed(&mut self, img: &DynamicImage, bbox: BBox) -> Result<Vec<f32>, RecognizeError> {
        let mut data = Vec::with_capacity(3 * SZ * SZ);
        preprocess_into(img, bbox, &mut data);
        let input = Tensor::from_array(([1usize, 3, SZ, SZ], data.into_boxed_slice()))?;
        let outputs = self.session.run(ort::inputs![input])?;
        if outputs.len() == 0 {
            return Err(RecognizeError::ClassificationOutputEmpty);
        }
        let (_shape, flat) = outputs[0].try_extract_tensor::<f32>()?;
        if flat.len() != DIM {
            return Err(RecognizeError::ModelLoad(format!(
                "图像塔输出维度应为 {DIM}，实际 {}",
                flat.len()
            )));
        }
        Ok(l2_normalize(flat))
    }

    fn scores_to_classified(
        &self,
        catalog: &CatalogDb,
        scores: &[(f32, u32)],
    ) -> Result<Classified, RecognizeError> {
        let (top_score, top_idx) =
            *scores.last().ok_or(RecognizeError::ClassificationOutputEmpty)?;
        let taxon = self.build_taxon(catalog, top_idx as usize);
        let candidates = scores
            .iter()
            .rev()
            .skip(1)
            .map(|&(score, idx)| TaxonCandidate {
                class_index: idx,
                // 与 Top-1 同一标度：余弦 × 100（不是 softmax 概率，见 ADR 0008 未决项）
                confidence: score * 100.0,
                taxon: self.build_taxon(catalog, idx as usize),
            })
            .collect();
        Ok(Classified {
            taxon,
            class_index: Some(top_idx),
            confidence: Some(top_score * 100.0),
            candidates,
            // 标签本身就是物种结论 → 只要检索出了结果就算有结论
            failure: RecognitionFailureStage::None,
        })
    }

    /// 标签下标 → TaxonMatch：中文名优先用 zh_names（覆盖全部标签），名录只补主键与缺的中文名。
    fn build_taxon(&self, catalog: &CatalogDb, idx: usize) -> Option<TaxonMatch> {
        let (path, _common) = self.assets.labels.get(idx)?;
        let sci = species_of(path);
        let (cn, level) = zh_of(&self.assets.zh, path, &sci);
        let mut taxon = TaxonMatch {
            taxon_id: None,
            cn_name: cn,
            latin_name: sci,
            cn_level: level,
            ranks: path.clone(),
        };
        if let Some(from_catalog) = catalog.resolve_latin(&taxon.latin_name) {
            taxon.taxon_id = from_catalog.taxon_id;
            if taxon.cn_name.is_empty() {
                taxon.cn_name = from_catalog.cn_name;
                taxon.cn_level = CnLevel::Species;
            }
        }
        Some(taxon)
    }
}

fn l2_normalize(vec: &[f32]) -> Vec<f32> {
    let norm = vec
        .iter()
        .map(|x| x * x)
        .sum::<f32>()
        .sqrt()
        .max(f32::MIN_POSITIVE);
    vec.iter().map(|x| x / norm).collect()
}

/// 七级路径 → 学名。TreeOfLife 的 `species` 字段不一定是种加词（11317 条是
/// 「属名+种加词」或「种加词+命名人」），种加词一律小写，所以首词大写即属名。
/// 与 bioclip_demo/src/main.rs::species_of 及 build_taxon_pack.py 同一套规则。
pub(crate) fn species_of(path: &[String]) -> String {
    let genus = path.get(5).map_or("", String::as_str);
    let toks: Vec<&str> = path.get(6).map_or("", String::as_str).split_whitespace().collect();
    if toks.len() >= 2 && toks[0].starts_with(char::is_uppercase) {
        format!("{} {}", toks[0], toks[1])
    } else if let Some(first) = toks.first() {
        format!("{genus} {first}").trim().to_string()
    } else {
        genus.to_string()
    }
}

/// 中文名三级回落：种 → 属 → 科 → 无。空串不算命中。
pub(crate) fn zh_of(
    zh: &HashMap<String, String>,
    path: &[String],
    sci: &str,
) -> (String, CnLevel) {
    let genus = path.get(5).map_or("", String::as_str);
    let family = path.get(4).map_or("", String::as_str);
    for (key, level) in [(sci, CnLevel::Species), (genus, CnLevel::Genus), (family, CnLevel::Family)] {
        if let Some(v) = zh.get(key) {
            if !v.is_empty() {
                return (v.clone(), level);
            }
        }
    }
    (String::new(), CnLevel::Missing)
}

/// 裁片默认上下文外扩比例（四边各按原始宽/高的 15% 外扩，clamp 到 `[0, 1]`）。
/// 保留姿态与生境线索；后续仍保持直接 squash 到 224×224，与文本 embedding 配方一致。
pub const DEFAULT_CONTEXT_PAD_RATIO: f32 = 0.15;

/// 小裁片保护默认短边阈值（像素，按外扩前原始主体框计算）。
///
/// 结合 `SOURCE_MAX_SIDE = 2048` 选定 32px（而非设计初稿的 64px）：
/// - 2048×1365 源图上，切片检出占画面 2% 宽（~41px）或 2.5% 高（~34px）的远处小鸟
///   仍能正常送入 BioCLIP，避免把切片刚救回来的小鸟又被 64px 阈值整批拒掉；
/// - 同时保持 `SOURCE_MAX_SIDE = 2048` 不变，继续复用 2560px 母版快解，单鸟照耗时零回归；
/// - 短边 < 32px（ViT-L/14 每 14×14 patch 不足 2px）的极小光斑直接保护为 `NeedsReview(Classification)`。
pub const DEFAULT_MIN_CROP_SHORT_SIDE: u32 = 32;

/// 归一化主体框四边各按自身宽高的 `pad_ratio` 外扩上下文，并 clamp 到 `[0, 1]`。
///
/// - 自动修正反向框（`x1 > x2` / `y1 > y2`）；
/// - `pad_ratio <= 0` 或非有限数时不外扩（仅归一化并夹紧）；
/// - 整图框 `(0, 0, 1, 1)` 外扩后仍为 `(0, 0, 1, 1)`。
pub fn expand_bbox_with_context(bbox: BBox, pad_ratio: f32) -> BBox {
    let x1 = bbox.x1.min(bbox.x2).clamp(0.0, 1.0);
    let y1 = bbox.y1.min(bbox.y2).clamp(0.0, 1.0);
    let x2 = bbox.x2.max(bbox.x1).clamp(0.0, 1.0);
    let y2 = bbox.y2.max(bbox.y1).clamp(0.0, 1.0);
    let ratio = if pad_ratio.is_finite() {
        pad_ratio.max(0.0)
    } else {
        0.0
    };
    let dx = (x2 - x1) * ratio;
    let dy = (y2 - y1) * ratio;
    BBox::new(
        (x1 - dx).clamp(0.0, 1.0),
        (y1 - dy).clamp(0.0, 1.0),
        (x2 + dx).clamp(0.0, 1.0),
        (y2 + dy).clamp(0.0, 1.0),
    )
}

/// 计算归一化主体框在 `img_w × img_h` 图像上的像素宽高 `(w, h)`（不含上下文外扩）。
pub fn crop_pixel_dimensions(img_w: u32, img_h: u32, bbox: BBox) -> (u32, u32) {
    if img_w == 0 || img_h == 0 {
        return (0, 0);
    }
    let x1 = bbox.x1.min(bbox.x2).clamp(0.0, 1.0);
    let y1 = bbox.y1.min(bbox.y2).clamp(0.0, 1.0);
    let x2 = bbox.x2.max(bbox.x1).clamp(0.0, 1.0);
    let y2 = bbox.y2.max(bbox.y1).clamp(0.0, 1.0);
    let w = ((x2 - x1) * img_w as f32).round() as u32;
    let h = ((y2 - y1) * img_h as f32).round() as u32;
    (w, h)
}

/// 判断主体框在源图上的像素短边是否小于 `min_short_side`（按外扩前原始框计算）。
pub fn is_crop_too_small(img_w: u32, img_h: u32, bbox: BBox, min_short_side: u32) -> bool {
    let (w, h) = crop_pixel_dimensions(img_w, img_h, bbox);
    w.min(h) < min_short_side
}

/// RGB 图 → 外扩 15% 上下文裁片 → 追加 `[3, 224, 224]` f32 到 `out`（squash + Lanczos3 + CLIP 归一化）。
fn preprocess_into(img: &DynamicImage, bbox: BBox, out: &mut Vec<f32>) {
    let (orig_w, orig_h) = img.dimensions();
    let expanded = expand_bbox_with_context(bbox, DEFAULT_CONTEXT_PAD_RATIO);
    let x1 = expanded.x1;
    let y1 = expanded.y1;
    let x2 = expanded.x2;
    let y2 = expanded.y2;
    let cx1 = ((x1 * orig_w as f32).floor() as u32).min(orig_w.saturating_sub(1));
    let cy1 = ((y1 * orig_h as f32).floor() as u32).min(orig_h.saturating_sub(1));
    let cx2 = ((x2 * orig_w as f32).ceil() as u32).max(cx1 + 1).min(orig_w.max(1));
    let cy2 = ((y2 * orig_h as f32).ceil() as u32).max(cy1 + 1).min(orig_h.max(1));
    let crop_w = (cx2 - cx1).clamp(1, orig_w.max(1));
    let crop_h = (cy2 - cy1).clamp(1, orig_h.max(1));
    let cropped: RgbImage = img.crop_imm(cx1, cy1, crop_w, crop_h).to_rgb8();
    let resized = image::imageops::resize(&cropped, SZ as u32, SZ as u32, FilterType::Lanczos3);

    let plane = SZ * SZ;
    let base = out.len();
    out.resize(base + 3 * plane, 0.0);
    for (i, px) in resized.pixels().enumerate() {
        for c in 0..3 {
            out[base + c * plane + i] = (px[c] as f32 / 255.0 - MEAN[c]) / STD[c];
        }
    }
}

/// 逐块 sgemm：feats [n, DIM] × emb [DIM, cols] → 每行 top-k 余弦，按分数升序（末尾最好）。
///
/// `allowed` 为可选地区过滤掩码（长度 = `cols`）：`Some` 时在 top-k 筛选内层直接跳过
/// `!mask[col]`，零矩阵拷贝、原始列号天然不变。
/// 检索是**内存带宽**瓶颈不是算力瓶颈（实测全量 851968 类 16ms/图，名录子集约 2ms/图）。
fn rank(
    feats: &[f32],
    emb: &[f32],
    dim: usize,
    cols: usize,
    topk: usize,
    allowed: Option<&[bool]>,
) -> Vec<Vec<(f32, u32)>> {
    assert_eq!(feats.len() % dim, 0, "特征数不是 DIM 的整数倍");
    if let Some(mask) = allowed {
        assert_eq!(mask.len(), cols, "地区过滤掩码长度与列数不一致");
    }
    let n = feats.len() / dim;
    let mut best: Vec<Vec<(f32, u32)>> = vec![Vec::with_capacity(topk + 1); n];
    let mut scores = vec![0f32; n * CLASS_CHUNK.min(cols)];
    for start in (0..cols).step_by(CLASS_CHUNK) {
        let cn = CLASS_CHUNK.min(cols - start);
        // SAFETY: feats 是 [n,dim] 行优先；emb 是 [dim,cols] 行优先，从第 start 列起，
        // 行跨 cols；scores 是 [n,cn] 行优先。dim/cols/cn 都由调用方与本函数保证一致。
        unsafe {
            matrixmultiply::sgemm(
                n,
                dim,
                cn,
                1.0,
                feats.as_ptr(),
                dim as isize,
                1,
                emb.as_ptr().add(start),
                cols as isize,
                1,
                0.0,
                scores.as_mut_ptr(),
                cn as isize,
                1,
            );
        }
        for (i, row) in best.iter_mut().enumerate() {
            let row_scores = &scores[i * cn..(i + 1) * cn];
            if let Some(mask) = allowed {
                let chunk_mask = &mask[start..start + cn];
                for (j, (&s, &ok)) in row_scores.iter().zip(chunk_mask.iter()).enumerate() {
                    if !ok || (row.len() == topk && s <= row[0].0) {
                        continue;
                    }
                    let pos = row.partition_point(|&(v, _)| v < s);
                    row.insert(pos, (s, (start + j) as u32));
                    if row.len() > topk {
                        row.remove(0);
                    }
                }
            } else {
                for (j, &s) in row_scores.iter().enumerate() {
                    if row.len() == topk && s <= row[0].0 {
                        continue;
                    }
                    let pos = row.partition_point(|&(v, _)| v < s);
                    row.insert(pos, (s, (start + j) as u32));
                    if row.len() > topk {
                        row.remove(0);
                    }
                }
            }
        }
    }
    best
}

/// 读 npy：只支持 v1/v2、`<f4`、C 序、2 维。返回 (行, 列, 行优先数据)。
fn load_npy(path: &Path) -> Result<(usize, usize, Vec<f32>), RecognizeError> {
    let bad = |m: String| RecognizeError::ModelLoad(format!("{}: {m}", path.display()));
    let mut f = std::fs::File::open(path)?;
    let mut pre = [0u8; 12];
    f.read_exact(&mut pre).map_err(|e| bad(format!("npy 文件太短: {e}")))?;
    if &pre[..6] != b"\x93NUMPY" {
        return Err(bad("不是 npy 文件".into()));
    }
    let (hlen, dict_off) = match pre[6] {
        1 => (u16::from_le_bytes([pre[8], pre[9]]) as usize, 10usize),
        2 => (u32::from_le_bytes(pre[8..12].try_into().unwrap()) as usize, 12usize),
        v => return Err(bad(format!("不支持的 npy 版本 {v}"))),
    };
    let mut dict = pre[dict_off..12].to_vec();
    dict.resize(hlen, 0);
    f.read_exact(&mut dict[12 - dict_off..]).map_err(|e| bad(format!("npy header 不完整: {e}")))?;
    let header = String::from_utf8_lossy(&dict).into_owned();
    if !header.contains("<f4") {
        return Err(bad(format!("只支持 little-endian float32: {header}")));
    }
    if !header.contains("False") {
        return Err(bad(format!("只支持 C 序: {header}")));
    }
    let dims: Vec<usize> = header
        .split("'shape': (")
        .nth(1)
        .ok_or_else(|| bad("header 里没有 shape".into()))?
        .split(')')
        .next()
        .unwrap_or("")
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    if dims.len() != 2 {
        return Err(bad(format!("只支持 2 维 npy: {header}")));
    }
    let (rows, cols) = (dims[0], dims[1]);
    let n = rows.checked_mul(cols).ok_or_else(|| bad("shape 溢出".into()))?;
    let mut data = vec![0f32; n];
    // SAFETY: f32 对齐 4；'<f4' 在小端平台与本机 f32 布局相同（x86_64/aarch64），
    // 缓冲区 n*4 字节由 vec![0f32; n] 保证。
    unsafe {
        let bytes = std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), n * 4);
        f.read_exact(bytes).map_err(|e| bad(format!("npy 数据段不完整: {e}")))?;
    }
    Ok((rows, cols, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_species_of_handles_messy_species_field() {
        assert_eq!(
            species_of(&p(&["Animalia", "Chordata", "Aves", "Passeriformes", "Muscicapidae", "Tarsiger", "cyanurus"])),
            "Tarsiger cyanurus"
        );
        // 种加词后跟命名人
        assert_eq!(
            species_of(&p(&["Archaeplastida", "Tracheophyta", "", "Rosales", "Rosaceae", "Prunus", "triloba Lindl."])),
            "Prunus triloba"
        );
        // species 自带属名且与 genus 列冲突 → 用 species 里的
        assert_eq!(
            species_of(&p(&["Animalia", "", "", "", "", "Charis", "Sarota acanthoides"])),
            "Sarota acanthoides"
        );
        // 亚种三名法只取到种
        assert_eq!(
            species_of(&p(&["Animalia", "", "", "", "", "Turdus", "merula merula"])),
            "Turdus merula"
        );
    }

    #[test]
    fn test_zh_of_three_level_fallback() {
        let path = p(&["Animalia", "Chordata", "Aves", "Passeriformes", "Muscicapidae", "Tarsiger", "cyanurus"]);
        let mut zh = HashMap::new();
        zh.insert("Muscicapidae".to_string(), "鸫科".to_string());
        assert_eq!(zh_of(&zh, &path, "Tarsiger cyanurus"), ("鸫科".to_string(), CnLevel::Family));
        zh.insert("Tarsiger".to_string(), "林鸲属".to_string());
        assert_eq!(zh_of(&zh, &path, "Tarsiger cyanurus"), ("林鸲属".to_string(), CnLevel::Genus));
        zh.insert("Tarsiger cyanurus".to_string(), "红胁蓝尾鸲".to_string());
        assert_eq!(zh_of(&zh, &path, "Tarsiger cyanurus"), ("红胁蓝尾鸲".to_string(), CnLevel::Species));
        // 空串不算命中，继续回落
        zh.insert("Tarsiger cyanurus".to_string(), String::new());
        assert_eq!(zh_of(&zh, &path, "Tarsiger cyanurus"), ("林鸲属".to_string(), CnLevel::Genus));
        // 三级都没有 → Missing，展示时会退到学名
        let empty = HashMap::new();
        assert_eq!(zh_of(&empty, &path, "Tarsiger cyanurus"), (String::new(), CnLevel::Missing));
    }

    #[test]
    fn test_rank_picks_argmax_and_orders_ascending() {
        // 2 张图 × 4 类：图 0 命中列 2，图 1 命中列 3
        let dim = DIM;
        let mut feats = vec![0f32; 2 * dim];
        feats[0] = 1.0;
        feats[dim + 1] = 1.0;
        let mut emb = vec![0f32; dim * 4];
        emb[2] = 1.0;
        emb[7] = 1.0;

        let best = rank(&feats, &emb, dim, 4, TOPK, None);
        assert_eq!(best[0].len(), 4);
        assert_eq!(*best[0].last().unwrap(), (1.0, 2));
        assert_eq!(*best[1].last().unwrap(), (1.0, 3));
        assert!(best[0].windows(2).all(|w| w[0].0 <= w[1].0), "top-k 应升序");
    }

    #[test]
    fn test_rank_respects_allowed_mask_and_preserves_original_col_indices() {
        // 4 类：列 2 分数最高 (1.0)，列 1 次高 (0.8)，列 3 第三 (0.5)，列 0 最低 (0.1)
        let dim = DIM;
        let mut feats = vec![0f32; dim];
        feats[0] = 1.0;
        let mut emb = vec![0f32; dim * 4];
        emb[0] = 0.1;
        emb[1] = 0.8;
        emb[2] = 1.0;
        emb[3] = 0.5;

        // 屏蔽列 2（模拟外省鸟种被地区掩码排除）→ top-1 应落到原始列 1，且返回原始列号
        let mask = [true, true, false, true];
        let best = rank(&feats, &emb, dim, 4, TOPK, Some(&mask));
        assert_eq!(best[0].len(), 3);
        assert_eq!(*best[0].last().unwrap(), (0.8, 1));
        assert_eq!(best[0][1], (0.5, 3));
        assert_eq!(best[0][0], (0.1, 0));
    }

    #[test]
    fn test_rank_keeps_only_topk() {
        let dim = DIM;
        let mut feats = vec![0f32; dim];
        feats[0] = 1.0;
        let cols = TOPK * 3;
        let mut emb = vec![0f32; dim * cols];
        for c in 0..cols {
            emb[c] = 1.0;
        }
        let best = rank(&feats, &emb, dim, cols, TOPK, None);
        assert_eq!(best[0].len(), TOPK);
    }

    #[test]
    fn test_load_npy_reads_v1_float32() {
        // 手写一个最小的 npy v1（shape (2,3)，'<f4'，C 序），验证解析器
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.npy");
        let mut header = b"{'descr': '<f4', 'fortran_order': False, 'shape': (2, 3), }".to_vec();
        while (10 + header.len()) % 64 != 0 {
            header.push(b' ');
        }
        header.push(b'\n');
        let mut bytes = b"\x93NUMPY".to_vec();
        bytes.push(1);
        bytes.push(0);
        bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&header);
        for v in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&path, &bytes).unwrap();

        let (rows, cols, data) = load_npy(&path).unwrap();
        assert_eq!((rows, cols), (2, 3));
        assert_eq!(data, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn test_load_npy_rejects_non_npy() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("bad.npy");
        std::fs::write(&path, b"not an npy at all").unwrap();
        assert!(load_npy(&path).is_err());
    }

    #[test]
    fn test_build_region_filter_semantics() {
        let mk = |path: Vec<String>| (path, String::new());
        // 0: 鸟A 有数据且在本省 → 允许；1: 鸟B 有数据但不在本省 → 排除；
        // 2: 鸟C 无数据（盲区）→ 允许；3: 非鸟（植物）→ 恒允许
        let labels = vec![
            mk(p(&["Animalia", "Chordata", "Aves", "Order", "Family", "GenusA", "spA"])),
            mk(p(&["Animalia", "Chordata", "Aves", "Order", "Family", "GenusB", "spB"])),
            mk(p(&["Animalia", "Chordata", "Aves", "Order", "Family", "GenusC", "spC"])),
            mk(p(&["Plantae", "Tracheophyta", "Magnoliopsida", "Order", "Family", "GenusD", "spD"])),
        ];
        let mut regions: HashMap<String, HashMap<String, u32>> = HashMap::new();
        regions.insert(
            "GenusA spA".into(),
            HashMap::from([("浙江省".to_string(), 3u32)]),
        );
        regions.insert(
            "GenusB spB".into(),
            HashMap::from([("云南省".to_string(), 2u32)]),
        );

        // 浙江省：允许 0（A 在本省）/ 2（C 无数据）/ 3（非鸟），排除 1（B 不在本省）
        let f = build_region_filter("浙江省", &labels, &regions).unwrap();
        assert_eq!(f.allowed, vec![true, false, true, true]);
        assert_eq!(f.active_cols(), 3);

        // 空地区（全国）→ 无过滤
        assert!(build_region_filter("", &labels, &regions).is_none());
        assert!(build_region_filter("   ", &labels, &regions).is_none());

        // 地区数据全空（盲区）→ 全部允许 → None（回落无过滤，不给空候选）
        assert!(build_region_filter("浙江省", &labels, &HashMap::new()).is_none());

        // 有数据但目标省一个都不中，且还有非鸟列 → 仍产生过滤（只留非鸟与盲区）
        let f2 = build_region_filter("西藏自治区", &labels, &regions).unwrap();
        assert_eq!(f2.allowed, vec![false, false, true, true]);
        assert_eq!(f2.active_cols(), 2);
    }

    #[test]
    fn test_build_region_filter_species_of_alignment() {
        // 学名口径必须与 species_of 一致：鸟种键是「属名 种加词」
        let path = p(&["Animalia", "Chordata", "Aves", "Passeriformes", "Corvidae", "Pica", "pica"]);
        let labels = vec![(path, String::new())];
        let mut regions = HashMap::new();
        regions.insert(
            "Pica pica".to_string(),
            HashMap::from([("浙江省".to_string(), 1u32)]),
        );
        // 非鸟列不存在，只此一列是鸟且在本省 → 全部允许 → None
        assert!(build_region_filter("浙江省", &labels, &regions).is_none());
        // 同名键在别省 → 排除唯一一列 → 全排除 → None（保守回退）
        let mut regions2 = HashMap::new();
        regions2.insert(
            "Pica pica".to_string(),
            HashMap::from([("云南省".to_string(), 5u32)]),
        );
        assert!(build_region_filter("浙江省", &labels, &regions2).is_none());
    }

    #[test]
    fn test_expand_bbox_with_context_center_edge_and_full_frame() {
        // 居中框 (0.2, 0.3) -> (0.4, 0.5)，宽高均为 0.2，四边各外扩 15% = 0.03
        let expanded = expand_bbox_with_context(BBox::new(0.2, 0.3, 0.4, 0.5), DEFAULT_CONTEXT_PAD_RATIO);
        assert!((expanded.x1 - 0.17).abs() < 1e-6);
        assert!((expanded.y1 - 0.27).abs() < 1e-6);
        assert!((expanded.x2 - 0.43).abs() < 1e-6);
        assert!((expanded.y2 - 0.53).abs() < 1e-6);

        // 贴边框：外扩后严格 clamp 到 [0, 1]
        let edge = expand_bbox_with_context(BBox::new(0.01, 0.85, 0.21, 0.99), DEFAULT_CONTEXT_PAD_RATIO);
        assert_eq!(edge.x1, 0.0);
        assert_eq!(edge.y2, 1.0);
        assert!((edge.x2 - 0.24).abs() < 1e-6);
        assert!((edge.y1 - (0.85 - 0.14 * 0.15)).abs() < 1e-6);

        // 整图框外扩仍为整图
        let full = expand_bbox_with_context(BBox::new(0.0, 0.0, 1.0, 1.0), DEFAULT_CONTEXT_PAD_RATIO);
        assert_eq!(full, BBox::new(0.0, 0.0, 1.0, 1.0));

        // 零比例 / 负比例 / NaN：不外扩
        let raw = BBox::new(0.2, 0.2, 0.6, 0.6);
        assert_eq!(expand_bbox_with_context(raw, 0.0), raw);
        assert_eq!(expand_bbox_with_context(raw, -0.5), raw);
        assert_eq!(expand_bbox_with_context(raw, f32::NAN), raw);
    }

    #[test]
    fn test_is_crop_too_small_thresholds_and_flock_small_bird() {
        // 2048×1365 源图上，占 2% 宽 × 2.5% 高的远处小鸟（~41×34 px）：
        // 在默认 32px 阈值下应放行，不会被误拒
        let flock_bird = BBox::new(0.50, 0.50, 0.52, 0.525);
        assert_eq!(crop_pixel_dimensions(2048, 1365, flock_bird), (41, 34));
        assert!(!is_crop_too_small(2048, 1365, flock_bird, DEFAULT_MIN_CROP_SHORT_SIDE));

        // 短边恰好 = 32px（边界）：放行
        let exact_32 = BBox::new(0.0, 0.0, 32.0 / 2048.0, 64.0 / 1365.0);
        assert!(!is_crop_too_small(2048, 1365, exact_32, DEFAULT_MIN_CROP_SHORT_SIDE));

        // 短边 31px（< 32px）：触发小裁片保护
        let tiny_31 = BBox::new(0.0, 0.0, 31.0 / 2048.0, 64.0 / 1365.0);
        assert!(is_crop_too_small(2048, 1365, tiny_31, DEFAULT_MIN_CROP_SHORT_SIDE));

        // 细长框：长边很大（200px）但短边仅 20px → 仍判定过小
        let thin = BBox::new(0.1, 0.1, 0.1 + 200.0 / 2048.0, 0.1 + 20.0 / 1365.0);
        assert!(is_crop_too_small(2048, 1365, thin, DEFAULT_MIN_CROP_SHORT_SIDE));

        // 零尺寸图或退化框 → 判定过小；阈值为 0 → 不拦截
        assert!(is_crop_too_small(0, 0, flock_bird, DEFAULT_MIN_CROP_SHORT_SIDE));
        assert!(is_crop_too_small(2048, 1365, BBox::new(0.5, 0.5, 0.5, 0.5), DEFAULT_MIN_CROP_SHORT_SIDE));
        assert!(!is_crop_too_small(2048, 1365, tiny_31, 0));
    }

    #[test]
    fn test_preprocess_into_uses_context_expansion_and_keeps_224_shape() {
        // 构造中心 100×100 纯白、四周纯黑的 200×200 图；
        // 对中心白块 (0.25..0.75) 做预处理，因外扩 15% 会带入周边黑色像素，
        // 输出的归一化均值应显著低于纯白（证明单框与批量共用的 preprocess_into 已启用扩边）。
        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(200, 200, |x, y| {
            if (50..150).contains(&x) && (50..150).contains(&y) {
                image::Rgb([255, 255, 255])
            } else {
                image::Rgb([0, 0, 0])
            }
        }));
        let mut out = Vec::new();
        preprocess_into(&img, BBox::new(0.25, 0.25, 0.75, 0.75), &mut out);
        assert_eq!(out.len(), 3 * SZ * SZ);
        // 纯白在 R 通道归一化值为 (1.0 - MEAN[0]) / STD[0] ≈ 1.93
        let white_r = (1.0 - MEAN[0]) / STD[0];
        let min_r = out[..SZ * SZ].iter().copied().fold(f32::INFINITY, f32::min);
        assert!(
            min_r < white_r - 1.0,
            "外扩 15% 上下文应带入周边黑色背景像素，实际 min_r={min_r}, white_r={white_r}"
        );
    }

    /// #[ignore] 实测 models/bioclip2_model_int8.onnx 动态 batch 支持与数值一致性。
    #[test]
    #[ignore]
    fn test_real_bioclip_dynamic_batch() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
        let model = workspace_root.join("models").join(MODEL_FILE);
        let taxon_dir = workspace_root.join("data").join("taxon");
        if !model.exists() || !taxon_dir.join(EMB_NPY).exists() {
            eprintln!("SKIP: 缺少 BioCLIP 资产");
            return;
        }
        let session = Session::builder(crate::ort_environment().unwrap())
            .unwrap()
            .commit_from_file(&model)
            .unwrap();
        let assets = BioClipAssets::load(&taxon_dir).unwrap();
        let mut clf = BioClipClassifier::new(session, assets);

        let img = DynamicImage::ImageRgb8(RgbImage::from_fn(400, 300, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        }));
        let bboxes = [
            BBox::new(0.0, 0.0, 0.5, 0.5),
            BBox::new(0.25, 0.25, 0.75, 0.75),
            BBox::new(0.5, 0.5, 1.0, 1.0),
        ];

        // 先预热一次排除首次 ORT 内存池分配干扰
        let _ = clf.embed(&img, bboxes[0]).unwrap();

        // 直接测 run_embed_batch（不走回退）确认模型本身支持动态 batch
        let mut batch_data = Vec::with_capacity(bboxes.len() * 3 * SZ * SZ);
        for &b in &bboxes {
            preprocess_into(&img, b, &mut batch_data);
        }
        let t0 = std::time::Instant::now();
        let batched = clf.run_embed_batch(bboxes.len(), batch_data);
        let t_batch = t0.elapsed();
        eprintln!("run_embed_batch(B=3) result={:?} elapsed={t_batch:?}", batched.as_ref().map(|v| v.len()));
        let batched = batched.expect("bioclip2_model_int8.onnx 批量推理应成功");
        assert_eq!(batched.len(), 3);

        // 与逐框 embed 对比数值一致性与耗时
        let t1 = std::time::Instant::now();
        let mut singles = Vec::new();
        for &b in &bboxes {
            singles.push(clf.embed(&img, b).unwrap());
        }
        let t_single = t1.elapsed();
        eprintln!("single loop (3x B=1) elapsed={t_single:?}");
        for i in 0..bboxes.len() {
            let max_diff = singles[i]
                .iter()
                .zip(batched[i].iter())
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            let cos: f32 = singles[i]
                .iter()
                .zip(batched[i].iter())
                .map(|(a, b)| a * b)
                .sum();
            eprintln!("  box {i}: max_abs_diff={max_diff:.6}, cos_sim={cos:.6}");
            assert!(cos > 0.99, "批量与单框特征余弦相似度过低: {cos}");
        }
    }
}
