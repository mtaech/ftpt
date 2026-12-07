//! 分类器后端接缝。
//!
//! 当前唯一实现是 BioCLIP（`bioclip.rs`）：名录子集余弦检索 → 标签本身就是学名 →
//! 名录只做补充。接缝保留是为了后续换/加通用分类模型时管线零改动——
//! 管线（检测、分类、交叉验证、进度、结果拼装）只认 `Classified`，不关心后端实现。

use image::DynamicImage;
use photo_domain::{BBox, RecognitionFailureStage, TaxonCandidate, TaxonMatch};

use crate::RecognizeError;
use crate::catalog::CatalogDb;

/// 一次分类 + 落到物种的结果。
pub struct Classified {
    /// Top-1 物种结论（None = 没落到任何物种）
    pub taxon: Option<TaxonMatch>,
    /// Top-1 识别器类别号（诊断用）
    pub class_index: Option<u32>,
    /// Top-1 置信度（0–100，BioCLIP 为余弦相似度 × 100）
    pub confidence: Option<f32>,
    /// 其余候选（不含 Top-1）
    pub candidates: Vec<TaxonCandidate>,
    /// 失败阶段：None = 有结论；Classification = 推理失败；Mapping = 推理成功但没落到物种
    pub failure: RecognitionFailureStage,
}

/// 识别后端。
///
/// `Send`：识别器要常驻缓存（`photo-ui` 的批量识别与框选识别共用同一个实例，
/// 装配一次约 1-2s），实例会跨到后台执行器线程。
pub trait Classifier: Send {
    /// 对给定区域分类并落到物种。
    ///
    /// 推理层故障返回 Err（管线映射为 NeedsReview(Classification)）；
    /// 业务失败（没映射上）体现在 `Classified::failure`。
    fn classify(
        &mut self,
        catalog: &CatalogDb,
        img: &DynamicImage,
        bbox: BBox,
    ) -> Result<Classified, RecognizeError>;

    /// 对同一张图上的多个候选框批量分类并落到物种。
    ///
    /// 默认逐框回退到 [`Classifier::classify`]；BioCLIP 实现会在单次矩阵检索（`rank`）
    /// 内完成所有主体的 top-k 排序，并尽量复用单次批量推理，大幅降低多主体场景内存带宽开销。
    /// 单个框失败只影响对应槽位，不拖垮同一张图里的其余主体。
    fn classify_batch(
        &mut self,
        catalog: &CatalogDb,
        img: &DynamicImage,
        bboxes: &[BBox],
    ) -> Vec<Result<Classified, RecognizeError>> {
        bboxes
            .iter()
            .map(|&bbox| self.classify(catalog, img, bbox))
            .collect()
    }

    /// 稳定标识：进日志与结果诊断（当前恒为 `"bioclip"`）
    fn backend(&self) -> &'static str;

    /// 资产版本（`class_index` 的语义依赖它；没有版本信息时为 None）
    fn asset_version(&self) -> Option<String> {
        None
    }

    /// 当前识别是否启用了地区过滤（诊断/冒烟用；默认无）。
    fn region_filter_active(&self) -> bool {
        false
    }

    /// 原地热切换地区过滤（空串切回全国 = 关闭过滤），返回切换后地区过滤是否生效。
    fn set_region(&mut self, _region: &str) -> bool {
        false
    }
}

