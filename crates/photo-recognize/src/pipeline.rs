//! 识别管线编排：输入解析 → 主体检测 → 批量分类 → 交叉验证 → 跨类去重与限数。
//!
//! ## 失败阶段 → 状态映射
//!
//! | 阶段 | 状态 | 说明 |
//! |------|------|------|
//! | 检测无框 | 退回整图识别 | 整图分类仍按下方分类/映射规则落状态 |
//! | 分类/检测推理异常 | `NeedsReview`(Classification) | 模型推理或解析异常 |
//! | 映射失败 | `NeedsReview`(Mapping) | 无映射或歧义映射 |
//! | 源文件不可用 | `NeedsReview`(Assets) | 图片文件不存在/无法解码 |
//! | 全部成功 | `Confirmed`(None) | 检测→分类→映射均成功 |

use image::DynamicImage;
use ort::session::Session;

use photo_domain::{
    BBox, Capture, FocusPoint, FocusShape, Recognition, RecognitionFailureStage, RecognitionStatus,
    SubjectRecognition, SubjectSource,
};

use crate::RecognizeError;
use crate::bioclip;
use crate::catalog::CatalogDb;
use crate::classifier::{Classified, Classifier};
use crate::detect;

/// 进度回调：进度 0.0-1.0 + 阶段文本
pub type ProgressCallback = dyn Fn(RecognitionProgress) + Send;

/// 识别进度信息
#[derive(Debug, Clone)]
pub struct RecognitionProgress {
    /// 进度值 (0.0-1.0)
    pub value: f32,
    /// 中文阶段描述
    pub stage: &'static str,
}

/// 识别输入源：允许调用方按场景传入原 Capture、已缓存母版字节或已预解码图像。
pub enum RecognizeInput<'a> {
    /// 磁盘源文件：经 `photo_engine::thumbnail::decode_image_for_recognition` 快速解码并 EXIF 旋正
    Capture(&'a Capture),
    /// 优先解码调用方已缓存的派生字节（如 2560px 母版），解码失败自动回退到 `capture`
    CachedBytes {
        capture: &'a Capture,
        bytes: &'a [u8],
    },
    /// 调用方已在预取线程解码并旋正好的图像（直接进入检测/分类，避免重复解码）
    Decoded {
        base_name: &'a str,
        image: DynamicImage,
    },
}

impl<'a> RecognizeInput<'a> {
    /// 供诊断日志使用的短名称。
    pub fn base_name(&self) -> &'a str {
        match self {
            Self::Capture(c) | Self::CachedBytes { capture: c, .. } => &c.base_name,
            Self::Decoded { base_name, .. } => base_name,
        }
    }
}

/// 识别模式：自动（全图检测或相机对焦点先验）或手动框选区域。
#[derive(Debug, Clone, Copy)]
pub enum RecognizeMode {
    /// 自动模式：`focus_override = Some` 跳过检测直接用对焦点 ROI 分类；`None` 走全图检测
    Auto {
        focus_override: Option<FocusPoint>,
    },
    /// 手动框选模式：跳过检测，直接对给定归一化 0–1 坐标的 `BBox` 分类
    Region(BBox),
}

/// 识别分类器选择模式（默认 `Auto`：高分鸟框智能分流 BirdTrace，非鸟走 BioCLIP 2）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClassifierMode {
    #[default]
    Auto,
    /// 强制专职鸟类模型（BirdTrace-FastViT-MA36-10K）：自动检测、整图兜底与手动框选均直走 BirdTrace
    /// （未加载 `birdtrace.onnx` 时回退 BioCLIP 2）
    BirdTraceOnly,
    /// 强制全物种模型（BioCLIP 2）：跳过 BirdTrace，全部走 BioCLIP 2
    BioClipOnly,
}

/// 识别管线选项（切片策略、主体上限、小裁片保护阈值与分类器选择），默认与原行为完全兼容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecognizeOptions {
    /// 群鸟切片检测模式（默认 [`detect::TileDetectionMode::Auto`]）
    pub tile_detection: detect::TileDetectionMode,
    /// 未触发切片时的主体上限（默认 8；触发切片后本轮自动放宽到 `max(max_subjects, 32)`）
    pub max_subjects: usize,
    /// 小裁片保护的像素短边下限（按外扩前原始框计算；默认 32px，0 表示关闭保护）
    pub min_crop_short_side: u32,
    /// 分类器选择模式（默认 [`ClassifierMode::Auto`]）
    pub classifier_mode: ClassifierMode,
}

impl Default for RecognizeOptions {
    fn default() -> Self {
        Self {
            tile_detection: detect::TileDetectionMode::Auto,
            max_subjects: detect::MAX_SUBJECTS,
            min_crop_short_side: bioclip::DEFAULT_MIN_CROP_SHORT_SIDE,
            classifier_mode: ClassifierMode::Auto,
        }
    }
}

impl RecognizeOptions {
    /// 本轮生效的主体上限：切片触发时自动放宽到至少 [`detect::TILED_MAX_SUBJECTS`]（32）。
    pub(crate) fn effective_max_subjects(&self, tiled: bool) -> usize {
        let base = self.max_subjects.max(1);
        if tiled {
            base.max(detect::TILED_MAX_SUBJECTS)
        } else {
            base
        }
    }
}

/// 识别源图长边上限（px）。检测/分类输入为 640/224，2048 源图足够；
/// 超限缩放在 `photo_engine::thumbnail::decode_*_for_recognition` 内部完成。
pub(crate) const SOURCE_MAX_SIDE: u32 = 2048;

/// 解析识别输入源为已按 EXIF Orientation 旋正、长边 ≤ [`SOURCE_MAX_SIDE`] 的 `DynamicImage`。
pub(crate) fn resolve_input(
    input: RecognizeInput<'_>,
) -> Result<DynamicImage, (RecognitionFailureStage, &'static str)> {
    match input {
        RecognizeInput::Decoded { image, .. } => Ok(image),
        RecognizeInput::CachedBytes { capture, bytes } => {
            if !bytes.is_empty() {
                match photo_engine::thumbnail::decode_bytes_for_recognition(bytes, SOURCE_MAX_SIDE)
                {
                    Ok(img) => return Ok(img),
                    Err(e) => {
                        tracing::warn!("[识别] 缓存派生图字节解码失败，回退源文件解码: {e}");
                    }
                }
            }
            decode_capture(capture)
        }
        RecognizeInput::Capture(capture) => decode_capture(capture),
    }
}

fn decode_capture(
    capture: &Capture,
) -> Result<DynamicImage, (RecognitionFailureStage, &'static str)> {
    let primary = capture
        .source_files
        .get(capture.primary_index)
        .or_else(|| capture.source_files.first())
        .ok_or((RecognitionFailureStage::Assets, "Capture 无源文件"))?;
    let path = &primary.path;

    if !path.exists() {
        return Err((RecognitionFailureStage::Assets, "识别源文件不存在"));
    }
    if primary.format.is_other() {
        return Err((RecognitionFailureStage::Assets, "视频不支持识别"));
    }

    photo_engine::thumbnail::decode_image_for_recognition(path, &primary.format, SOURCE_MAX_SIDE)
        .map_err(|e| {
            tracing::warn!("[识别] 图片解码失败: {} — {e}", path.display());
            (RecognitionFailureStage::Assets, "无法解码图片")
        })
}

/// 对焦点 ROI 的边长下限（归一化比例）：AF 区域/点没有鸟体范围信息，
/// 外扩后仍需保底尺寸，防止极小框（远处小鸟的 AF 区域可能很小）。
const FOCUS_MIN_SIDE_RATIO: f32 = 0.18;

/// 相机对焦点 → 分类用归一化 bbox（焦点优先路径的 ROI 构造，跳过 YOLO 检测）。
///
/// FocusPoint 的坐标/尺寸已全部归一化（相对 orientation 修正后的显示方向，
/// exif.rs `normalize_focus`），与 BBox 同一坐标系，直接在此空间构造：
/// Point 以 30% 图幅比例正方形；Circle 以圆心为中心按直径外扩 1.6×；
/// Rectangle 以中心外扩 1.4× 保持纵横比。统一夹紧 0-1（`BBox::new` 自带）。
/// 注：归一化空间的「正方形」在像素空间随图宽高比伸缩，ROI 本就是近似。
fn focus_to_bbox(fp: &FocusPoint) -> BBox {
    match fp.shape {
        FocusShape::Point => {
            // 无尺寸信息：以点为中心、30% 图幅比例的正方形（猜测鸟体范围）
            let side = 0.3f32.max(FOCUS_MIN_SIDE_RATIO);
            BBox::new(
                fp.x - side / 2.0,
                fp.y - side / 2.0,
                fp.x + side / 2.0,
                fp.y + side / 2.0,
            )
        }
        FocusShape::Circle => {
            // 圆心 + 直径（归一化）：外扩 1.6× 并保底下限（AF 区域通常小于鸟体）
            let side = (fp.width.max(0.0) * 1.6).max(FOCUS_MIN_SIDE_RATIO);
            BBox::new(
                fp.x - side / 2.0,
                fp.y - side / 2.0,
                fp.x + side / 2.0,
                fp.y + side / 2.0,
            )
        }
        FocusShape::Rectangle => {
            // 左上角 + 宽高（归一化）：以中心外扩 1.4×，保持纵横比并保底下限
            let rw = (fp.width.max(0.0) * 1.4).max(FOCUS_MIN_SIDE_RATIO);
            let rh = (fp.height.max(0.0) * 1.4).max(FOCUS_MIN_SIDE_RATIO);
            let cx = fp.x + fp.width / 2.0;
            let cy = fp.y + fp.height / 2.0;
            BBox::new(cx - rw / 2.0, cy - rh / 2.0, cx + rw / 2.0, cy + rh / 2.0)
        }
    }
}

/// 鸟框直接走专职鸟类分类器（BirdTrace）的最低检测分数门槛：
/// 高分干净鸟框直接 1-pass 走 BirdTrace（更快更准）；低分（0.25..0.50）或与非鸟前景重叠的
/// 可疑鸟框先经 BioCLIP 2 确认属于鸟纲（Aves），再交 BirdTrace 精认，杜绝非鸟误检绕过交叉验证。
const BIRD_SPECIALIST_DIRECT_MIN_SCORE: f32 = 0.50;

/// 鸟框与非鸟前景框（花/虫/哺乳/蘑菇等）重叠达到该 IoU 时，视为存在类别歧义，
/// 不直通 BirdTrace，先由 BioCLIP 2 裁定粗类。
const BIRD_SPECIALIST_CONFLICT_IOU: f32 = 0.35;

/// 直通 BirdTrace 后的置信度放行门槛（百分制 softmax 概率）：
/// ≥ 70% 的高置信鸟类结论直接放行（1-pass 无 BioCLIP 开销）；
/// < 70% 的低置信结论补做一次 BioCLIP 2 鸟纲（`Aves`）核验——若 BioCLIP 也确认为鸟纲则保留
/// BirdTrace 精认结果，否则改用 BioCLIP 非鸟结论让下游交叉验证剔除误检框（防植物/昆虫误检成鸟）。
const BIRD_SPECIALIST_VERIFY_BELOW_CONFIDENCE: f32 = 70.0;

/// 带显式选项的统一识别入口：支持双检测器融合、切片策略、鸟类专职分类分流、动态主体上限与小裁片保护。
#[allow(clippy::too_many_arguments)]
pub(crate) fn recognize_input_with_options(
    detection_session: &mut Session,
    mut bird_detection_session: Option<&mut Session>,
    classifier: &mut dyn Classifier,
    bird_classifier: Option<&mut (dyn Classifier + 'static)>,
    catalog: &CatalogDb,
    input: RecognizeInput<'_>,
    mode: RecognizeMode,
    options: RecognizeOptions,
    on_progress: Option<&ProgressCallback>,
) -> Result<Recognition, RecognizeError> {
    let recognized_at = chrono::Utc::now().to_rfc3339();
    let base_name = input.base_name();
    tracing::debug!(
        "[识别] 进入识别: {base_name}（mode={:?}, options={:?}）",
        mode,
        options
    );

    // ---- 1. 输入源解析 ----
    let img = match resolve_input(input) {
        Ok(img) => img,
        Err((stage, msg)) => {
            tracing::warn!("[识别] 输入源解析失败: {base_name} — {msg}");
            let (status, failure_stage) = stage_to_status(stage, false);
            let bbox = match mode {
                RecognizeMode::Region(b) => Some(b),
                RecognizeMode::Auto { .. } => None,
            };
            return Ok(Recognition {
                status,
                taxon: None,
                class_index: None,
                confidence: None,
                bbox,
                candidates: vec![],
                failure_stage,
                recognized_at,
                subjects: vec![],
            });
        }
    };

    let mut bird_classifier = match options.classifier_mode {
        ClassifierMode::BioClipOnly => None,
        ClassifierMode::BirdTraceOnly if bird_classifier.is_none() => {
            tracing::warn!("[识别] 已请求仅用 BirdTrace，但 BirdTrace 模型未加载，回退 BioCLIP 2");
            None
        }
        ClassifierMode::Auto | ClassifierMode::BirdTraceOnly => bird_classifier,
    };

    match mode {
        // ---- 手动框选模式：跳过检测，按分类器模式分类 ----
        RecognizeMode::Region(bbox) => {
            report_progress(on_progress, 0.2, "图片加载完成");
            report_progress(on_progress, 0.5, "分类中");
            let subject = classify_single_for_mode(
                classifier,
                bird_classifier.as_deref_mut(),
                catalog,
                &img,
                bbox,
                0,
                options.classifier_mode,
            );
            report_progress(on_progress, 0.85, "结果整理中");
            Ok(build_recognition(vec![subject], recognized_at))
        }

        // ---- 焦点优先路径：跳过检测，用相机对焦点 ROI 直接分类 ----
        RecognizeMode::Auto {
            focus_override: Some(fp),
        } => {
            report_progress(on_progress, 0.1, "图片加载完成");
            report_progress(on_progress, 0.35, "对焦点定位");
            let bbox = focus_to_bbox(&fp);
            report_progress(on_progress, 0.5, "检测完成");
            report_progress(on_progress, 0.7, "分类中");
            let subject = classify_single_for_mode(
                classifier,
                bird_classifier.as_deref_mut(),
                catalog,
                &img,
                bbox,
                0,
                options.classifier_mode,
            );
            report_progress(on_progress, 0.85, "结果整理中");
            Ok(build_recognition(vec![subject], recognized_at))
        }

        // ---- 全图双模型检测 → 按需切片检测 → 小裁片保护 + 批量分类 → 交叉验证 → 跨类去重与限数 ----
        RecognizeMode::Auto {
            focus_override: None,
        } => {
            report_progress(on_progress, 0.1, "图片加载完成");

            let (img_w, img_h) = (img.width(), img.height());
            let (det_input, det_meta) = detect::prepare_letterbox_input(&img);
            report_progress(on_progress, 0.35, "检测中");
            let full_raw = match detect::run_dual_detection_raw(
                detection_session,
                bird_detection_session.as_deref_mut(),
                &det_input,
                det_meta,
            ) {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("[识别] 检测系统错误: {e}");
                    let (status, failure_stage) =
                        stage_to_status(RecognitionFailureStage::Classification, false);
                    return Ok(Recognition {
                        status,
                        taxon: None,
                        class_index: None,
                        confidence: None,
                        bbox: None,
                        candidates: vec![],
                        failure_stage,
                        recognized_at,
                        subjects: vec![],
                    });
                }
            };
            let full_cand_limit =
                detect::MAX_CANDIDATES.max(options.effective_max_subjects(false));
            let full_dets = detect::pick_subjects_with_limit(&full_raw, full_cand_limit);

            // 按整图检测结果决定是否触发 2×2 / 3×3 切片检测（普通单鸟照返回 None，零额外耗时）
            let (detections, tiled) = if let Some(grid_n) =
                detect::choose_tile_grid(img_w, img_h, &full_dets, options.tile_detection)
            {
                report_progress(on_progress, 0.42, "切片检测中");
                // 纯鸟/哺乳群（整图 ≥ 6 框且全部前景均为鸟/哺乳/动物）升 3×3 时，
                // 若 bird_det 已启用则切片只跑 bird_det，省去 9 片重复 org_det 开销（~0.85s）
                let bird_only_tiles = grid_n >= 3
                    && bird_detection_session.is_some()
                    && !full_dets.is_empty()
                    && full_dets.iter().all(|d| {
                        matches!(
                            d.class_name,
                            "bird" | "animal" | "mammal" | "plant" | "tree" | "grass" | "leaf"
                        )
                    });
                let dets = run_tiled_detection(
                    (!bird_only_tiles).then_some(&mut *detection_session),
                    bird_detection_session.as_deref_mut(),
                    &img,
                    base_name,
                    full_raw.clone(),
                    grid_n,
                    &options,
                );
                (dets, true)
            } else {
                (full_dets, false)
            };
            let effective_max_subjects = options.effective_max_subjects(tiled);
            report_progress(on_progress, 0.5, "检测完成");

            // 检测无框 → 直接退回整图识别
            if detections.is_empty() {
                tracing::debug!("[识别] {base_name} 未检出主体，退回整图识别");
                report_progress(on_progress, 0.5, "整图识别");
                let subject = classify_single_for_mode(
                    classifier,
                    bird_classifier.as_deref_mut(),
                    catalog,
                    &img,
                    BBox::new(0.0, 0.0, 1.0, 1.0),
                    0,
                    options.classifier_mode,
                );
                report_progress(on_progress, 0.85, "结果整理中");
                return Ok(build_recognition(vec![subject], recognized_at));
            }

            // 小裁片保护 + 按分类器模式批量分类
            report_progress(on_progress, 0.7, "分类中");
            let classified = classify_detections_for_mode(
                classifier,
                bird_classifier.as_deref_mut(),
                catalog,
                &img,
                &detections,
                options.min_crop_short_side,
                options.classifier_mode,
            );

            // 先交叉验证剔除粗类/细类不自洽的误检框，再清理伴生枝叶背景 + 跨类去重 + 动态上限截断
            let det_classes: Vec<&str> = detections.iter().map(|d| d.class_name).collect();
            let mut subjects = prune_subjects_with_limit(
                classified,
                &det_classes,
                effective_max_subjects,
            );

            // 交叉验证清空救场：整图框全被判为不自洽（如仅框出树冠但图中有鸟）且尚未切片时，
            // 在 Auto 模式且图边 ≥ 640px 下补跑一次 2×2 切片，仍无主体才退回整图识别。
            if subjects.is_empty()
                && !tiled
                && options.tile_detection == detect::TileDetectionMode::Auto
                && img_w.max(img_h) >= detect::TILE_RESCUE_MIN_SIDE
            {
                tracing::debug!(
                    "[识别] {base_name} 整图 {} 框未通过交叉验证，触发 2×2 切片救场",
                    detections.len()
                );
                report_progress(on_progress, 0.76, "切片检测中");
                let rescue_dets = run_tiled_detection(
                    Some(&mut *detection_session),
                    bird_detection_session.as_deref_mut(),
                    &img,
                    base_name,
                    full_raw,
                    2,
                    &options,
                );
                if !rescue_dets.is_empty() {
                    let rescue_classified = classify_detections_for_mode(
                        classifier,
                        bird_classifier.as_deref_mut(),
                        catalog,
                        &img,
                        &rescue_dets,
                        options.min_crop_short_side,
                        options.classifier_mode,
                    );
                    let rescue_classes: Vec<&str> =
                        rescue_dets.iter().map(|d| d.class_name).collect();
                    subjects = prune_subjects_with_limit(
                        rescue_classified,
                        &rescue_classes,
                        options.effective_max_subjects(true),
                    );
                }
            }

            if subjects.is_empty() {
                tracing::debug!(
                    "[识别] {base_name} 的 {} 个检测框全部未通过交叉验证，退回整图识别",
                    detections.len()
                );
                report_progress(on_progress, 0.8, "整图识别");
                let subject = classify_single_for_mode(
                    classifier,
                    bird_classifier.as_deref_mut(),
                    catalog,
                    &img,
                    BBox::new(0.0, 0.0, 1.0, 1.0),
                    0,
                    options.classifier_mode,
                );
                report_progress(on_progress, 0.85, "结果整理中");
                return Ok(build_recognition(vec![subject], recognized_at));
            }

            report_progress(on_progress, 0.85, "结果整理中");
            Ok(build_recognition(subjects, recognized_at))
        }
    }
}

/// 运行 `grid_n × grid_n` 切片检测（双模型或纯群鸟 `bird_det` 快速路径），
/// 合并整图与全部切片原始候选并做跨片去重。
fn run_tiled_detection(
    mut detection_session: Option<&mut Session>,
    mut bird_detection_session: Option<&mut Session>,
    img: &DynamicImage,
    base_name: &str,
    mut all_candidates: Vec<detect::Candidate>,
    grid_n: u32,
    options: &RecognizeOptions,
) -> Vec<detect::DetectionResult> {
    let (img_w, img_h) = (img.width(), img.height());
    let tiles = detect::generate_tile_grid(img_w, img_h, grid_n, detect::DEFAULT_TILE_OVERLAP);
    tracing::debug!(
        "[识别] {base_name} 触发 {grid_n}×{grid_n} 切片检测（整图原始 {} 候选，源图 {}×{}，org_det={}）",
        all_candidates.len(),
        img_w,
        img_h,
        detection_session.is_some()
    );
    for tile in tiles {
        let (tile_input, tile_meta) = detect::prepare_tile_letterbox_input(img, tile);
        match detect::run_dual_detection_tile_raw(
            detection_session.as_deref_mut(),
            bird_detection_session.as_deref_mut(),
            &tile_input,
            tile_meta,
            tile,
            img_w,
            img_h,
        ) {
            Ok(mapped) => all_candidates.extend(mapped),
            Err(e) => {
                tracing::warn!(
                    "[识别] {base_name} 切片 {:?} 检测失败，跳过该片: {e}",
                    tile
                );
            }
        }
    }
    let tiled_cand_limit =
        detect::TILED_MAX_CANDIDATES.max(options.effective_max_subjects(true) * 2);
    detect::pick_subjects_with_limit(&all_candidates, tiled_cand_limit)
}

/// 分类后主体裁剪（默认上限 [`detect::MAX_SUBJECTS`] = 8）。
#[cfg(test)]
fn prune_subjects(
    subjects: Vec<SubjectRecognition>,
    det_classes: &[&str],
) -> Vec<SubjectRecognition> {
    prune_subjects_with_limit(subjects, det_classes, detect::MAX_SUBJECTS)
}

/// 分类后主体裁剪：先交叉验证剔除误检框，再剔除伴生枝叶背景（仅当存在经验证的脊椎动物主体时），
/// 最后做跨类 IoU/包含去重 + 截断到 `max_subjects` + 连续重排 `index`。
///
/// 顺序不可颠倒：如果先跨类去重，同一位置的高分误检框（例如 `bird 0.72` 实为植物）
/// 会先把低分真框（`flower 0.65`）顶掉，随后误检框又被交叉验证丢弃，导致真框丢失。
fn prune_subjects_with_limit(
    subjects: Vec<SubjectRecognition>,
    det_classes: &[&str],
    max_subjects: usize,
) -> Vec<SubjectRecognition> {
    let validated_pairs = cross_validate_subject_pairs(subjects, det_classes);
    let cleaned = filter_incidental_foliage_backdrop(validated_pairs);
    dedup_and_cap_subjects_with_limit(cleaned, max_subjects)
}

/// 候选框交叉验证（保留对应检测粗类，供后续伴生枝叶清理使用）。
fn cross_validate_subject_pairs<'a>(
    subjects: Vec<SubjectRecognition>,
    det_classes: &[&'a str],
) -> Vec<(SubjectRecognition, &'a str)> {
    let mut kept = Vec::with_capacity(subjects.len());
    for (subject, &det_class) in subjects.into_iter().zip(det_classes.iter()) {
        let consistent = subject
            .taxon
            .as_ref()
            .map_or(true, |t| detect::class_is_consistent(det_class, &t.ranks));
        if consistent {
            kept.push((subject, det_class));
        } else {
            let latin = subject
                .taxon
                .as_ref()
                .map(|t| t.latin_name.clone())
                .unwrap_or_default();
            tracing::debug!(
                "[识别] 交叉验证丢弃误检框: 检测器={det_class} 分类器={latin} bbox={:?}",
                subject.bbox
            );
        }
    }
    for (i, (subject, _)) in kept.iter_mut().enumerate() {
        subject.index = i as u32;
    }
    kept
}

/// 当画面中已确认存在鸟/哺乳/爬行等动物主体时，丢弃伴生生境植被（`plant` / `tree` / `grass` / `leaf`），
/// 避免拍鸟图把背景草丛/芦苇/树枝混入校核主体列表；`flower` / `fruit` / `insect` 等前景主体不受影响。
/// 必须在交叉验证**之后**调用，防止植物图上的误检鸟框把真植物误杀。
fn filter_incidental_foliage_backdrop(
    pairs: Vec<(SubjectRecognition, &str)>,
) -> Vec<SubjectRecognition> {
    let has_verified_vertebrate = pairs.iter().any(|(s, cls)| {
        s.taxon.is_some()
            && matches!(
                *cls,
                "bird" | "animal" | "mammal" | "reptile" | "amphibian" | "fish"
            )
    });
    if !has_verified_vertebrate {
        return pairs.into_iter().map(|(s, _)| s).collect();
    }
    let filtered: Vec<SubjectRecognition> = pairs
        .into_iter()
        .filter(|(_, cls)| !matches!(*cls, "plant" | "tree" | "grass" | "leaf"))
        .map(|(s, _)| s)
        .collect();
    filtered
}

/// 候选框交叉验证：丢掉「检测器粗类与分类器细类不自洽」的误检框，并把 index 重排成连续。
#[cfg(test)]
fn cross_validate_subjects(
    subjects: Vec<SubjectRecognition>,
    det_classes: &[&str],
) -> Vec<SubjectRecognition> {
    cross_validate_subject_pairs(subjects, det_classes)
        .into_iter()
        .map(|(s, _)| s)
        .collect()
}

/// 跨类 IoU 去重 + 截断到默认 [`detect::MAX_SUBJECTS`]（8）。
#[cfg(test)]
fn dedup_and_cap_subjects(subjects: Vec<SubjectRecognition>) -> Vec<SubjectRecognition> {
    dedup_and_cap_subjects_with_limit(subjects, detect::MAX_SUBJECTS)
}

/// 跨类 IoU/包含去重（阈值 [`detect::DUP_IOU_THRESHOLD`]）+ 截断到 `max_subjects` + 连续重排 `index`。
///
/// 输入按检测置信度降序排列：高分框优先保留，与已保留框重叠 ≥ 0.5 或被严格包含的小局部框跳过。
fn dedup_and_cap_subjects_with_limit(
    subjects: Vec<SubjectRecognition>,
    max_subjects: usize,
) -> Vec<SubjectRecognition> {
    let limit = max_subjects.max(1);
    let mut kept: Vec<SubjectRecognition> = Vec::with_capacity(subjects.len().min(limit));
    for subject in subjects {
        if kept.len() >= limit {
            break;
        }
        let area_s = detect::bbox_area(subject.bbox);
        if kept.iter().any(|k| {
            detect::iou(&k.bbox, &subject.bbox) >= detect::DUP_IOU_THRESHOLD
                || (area_s < detect::bbox_area(k.bbox) * 0.65
                    && detect::ioa_smaller(&k.bbox, &subject.bbox) >= 0.85)
        }) {
            continue;
        }
        kept.push(subject);
    }
    for (i, subject) in kept.iter_mut().enumerate() {
        subject.index = i as u32;
    }
    kept
}

/// 判断物种结论是否属于鸟纲（`ranks[2] == "Aves"`）。
fn is_bird_taxon(taxon: Option<&photo_domain::TaxonMatch>) -> bool {
    taxon.is_some_and(|t| t.ranks.get(2).is_some_and(|c| c == "Aves"))
}

/// 判断第 `idx` 个检测框是否可直接 1-pass 分流到专职鸟类分类器（BirdTrace）：
/// - 必须是 `"bird"` 且检测分数 ≥ [`BIRD_SPECIALIST_DIRECT_MIN_SCORE`]（0.40）
/// - 不得与任何非鸟前景类（花/虫/哺乳/蘑菇/爬行/两栖/鱼等）显著重叠（IoU ≥ 0.35）
///
/// 不满足上述条件的低分或歧义 `"bird"` 框先由 BioCLIP 2 裁定粗类，确认为 `Aves` 后再交 BirdTrace 精认；
/// 这样既让正常鸟框免去双模型耗时，又绝不让误检花/虫/松鼠绕过交叉验证。
fn should_route_direct_to_bird_specialist(
    detections: &[detect::DetectionResult],
    idx: usize,
) -> bool {
    let Some(det) = detections.get(idx) else {
        return false;
    };
    if det.class_name != "bird" || det.raw_score < BIRD_SPECIALIST_DIRECT_MIN_SCORE {
        return false;
    }
    let has_conflicting_non_bird = detections.iter().enumerate().any(|(j, other)| {
        j != idx
            && !matches!(
                other.class_name,
                "bird" | "animal" | "plant" | "tree" | "grass" | "leaf"
            )
            && detect::iou(&det.bbox, &other.bbox) >= BIRD_SPECIALIST_CONFLICT_IOU
    });
    !has_conflicting_non_bird
}

/// 带可选 BirdTrace 分流的多主体批量分类（含小裁片保护）：
/// - 未启用 `bird_classifier` 时与 [`classify_subjects_batch_guarded`] 完全等价；
/// - 启用 `bird_classifier` 时：
///   1. 高分干净 `"bird"` 框直通 BirdTrace（1-pass，更快更准；若推理异常自动回退 BioCLIP 2）
///   2. 其余框（非鸟 + 低分/冲突 `"bird"` 框）批量送 BioCLIP 2
///   3. 第 2 步中经 BioCLIP 2 确认为 `Aves` 的 `"bird"` 框再交 BirdTrace 精认（失败保留 BioCLIP 结论）
fn classify_detections_batch_guarded(
    classifier: &mut dyn Classifier,
    bird_classifier: Option<&mut (dyn Classifier + 'static)>,
    catalog: &CatalogDb,
    img: &DynamicImage,
    detections: &[detect::DetectionResult],
    min_crop_short_side: u32,
) -> Vec<SubjectRecognition> {
    let Some(bc) = bird_classifier else {
        let bboxes: Vec<BBox> = detections.iter().map(|d| d.bbox).collect();
        return classify_subjects_batch_guarded(classifier, catalog, img, &bboxes, min_crop_short_side);
    };

    let (img_w, img_h) = (img.width(), img.height());
    let guard_active = min_crop_short_side > 0
        && img_w.min(img_h) >= min_crop_short_side.saturating_mul(4);
    let mut out: Vec<Option<SubjectRecognition>> = (0..detections.len()).map(|_| None).collect();
    let mut direct_bird_slots = Vec::new();
    let mut direct_bird_bboxes = Vec::new();
    let mut general_slots = Vec::new();
    let mut general_bboxes = Vec::new();
    let mut birdtrace_fallback_slots = std::collections::HashSet::new();
    // 直通 BirdTrace 但置信度低于 `BIRD_SPECIALIST_VERIFY_BELOW_CONFIDENCE` 的暂存结果：
    // 一并送入 BioCLIP 2 批量核验是否为 `Aves`，确认为鸟则保留 BirdTrace 精认，否则用 BioCLIP 非鸟结论交由交叉验证丢弃。
    let mut pending_verify_birdtrace: std::collections::HashMap<usize, SubjectRecognition> =
        std::collections::HashMap::new();

    for (i, det) in detections.iter().enumerate() {
        let bbox = det.bbox;
        if guard_active && bioclip::is_crop_too_small(img_w, img_h, bbox, min_crop_short_side) {
            let (cw, ch) = bioclip::crop_pixel_dimensions(img_w, img_h, bbox);
            tracing::debug!(
                "[识别] 主体 {i} 裁片过小 ({cw}×{ch}px < {min_crop_short_side}px)，跳过分类转待复核"
            );
            out[i] = Some(SubjectRecognition {
                index: i as u32,
                bbox,
                taxon: None,
                class_index: None,
                confidence: None,
                candidates: vec![],
                failure: RecognitionFailureStage::Detection,
                source: SubjectSource::Auto,
                verified: false,
            });
        } else if should_route_direct_to_bird_specialist(detections, i) {
            direct_bird_slots.push(i);
            direct_bird_bboxes.push(bbox);
        } else {
            general_slots.push(i);
            general_bboxes.push(bbox);
        }
    }

    // 1. 高分干净鸟框直通 BirdTrace；低置信结论转入 BioCLIP 鸟纲核验，推理异常时无缝回退 BioCLIP 2
    if !direct_bird_bboxes.is_empty() {
        let bt_results = bc.classify_batch(catalog, img, &direct_bird_bboxes);
        for ((slot, bbox), res) in direct_bird_slots
            .into_iter()
            .zip(direct_bird_bboxes.into_iter())
            .zip(bt_results.into_iter())
        {
            match res {
                Ok(c) if c.taxon.is_some() => {
                    let conf = c.confidence.unwrap_or(0.0);
                    let subj = classified_to_subject(slot as u32, bbox, Ok(c));
                    if conf >= BIRD_SPECIALIST_VERIFY_BELOW_CONFIDENCE {
                        out[slot] = Some(subj);
                    } else {
                        tracing::debug!(
                            "[识别] BirdTrace 主体 {slot} 置信度偏低 ({conf:.1}% < {BIRD_SPECIALIST_VERIFY_BELOW_CONFIDENCE:.0}%)，补做 BioCLIP 鸟纲核验"
                        );
                        pending_verify_birdtrace.insert(slot, subj);
                        general_slots.push(slot);
                        general_bboxes.push(bbox);
                    }
                }
                Ok(_) => {
                    tracing::warn!("[识别] BirdTrace 主体 {slot} 未映射到物种，回退 BioCLIP 2");
                    birdtrace_fallback_slots.insert(slot);
                    general_slots.push(slot);
                    general_bboxes.push(bbox);
                }
                Err(e) => {
                    tracing::warn!("[识别] BirdTrace 主体 {slot} 推理异常，回退 BioCLIP 2: {e}");
                    birdtrace_fallback_slots.insert(slot);
                    general_slots.push(slot);
                    general_bboxes.push(bbox);
                }
            }
        }
    }

    // 2. 非鸟框 + 低分/冲突鸟框 + 低置信待核验框 + BirdTrace 回退框统一送 BioCLIP 2 批量推理
    if !general_bboxes.is_empty() {
        let bio_results = classifier.classify_batch(catalog, img, &general_bboxes);
        let mut refine_slots = Vec::new();
        let mut refine_bboxes = Vec::new();
        for ((slot, bbox), res) in general_slots
            .into_iter()
            .zip(general_bboxes.into_iter())
            .zip(bio_results.into_iter())
        {
            let bio_subj = classified_to_subject(slot as u32, bbox, res);
            if let Some(bt_subj) = pending_verify_birdtrace.remove(&slot) {
                // 低置信直通 BirdTrace 核验：BioCLIP 也确认为鸟纲则保留 BirdTrace 精认；
                // 若 BioCLIP 判为非鸟（花/叶/虫等），改用 BioCLIP 结论让交叉验证剔除误检框。
                if is_bird_taxon(bio_subj.taxon.as_ref()) {
                    out[slot] = Some(bt_subj);
                } else {
                    tracing::debug!(
                        "[识别] BirdTrace 主体 {slot} 未通过 BioCLIP 鸟纲核验（BioCLIP={:?}），交由交叉验证过滤",
                        bio_subj.taxon.as_ref().map(|t| t.latin_name.as_str())
                    );
                    out[slot] = Some(bio_subj);
                }
                continue;
            }
            // 低分/冲突鸟框经 BioCLIP 确认为 Aves 后，再交 BirdTrace 精认
            if !birdtrace_fallback_slots.contains(&slot)
                && detections[slot].class_name == "bird"
                && is_bird_taxon(bio_subj.taxon.as_ref())
            {
                refine_slots.push(slot);
                refine_bboxes.push(bbox);
            }
            out[slot] = Some(bio_subj);
        }

        // 3. 对经 BioCLIP 验证为鸟纲的低分/冲突鸟框执行 BirdTrace 精认（失败保留 BioCLIP 结论）
        if !refine_bboxes.is_empty() {
            let refined = bc.classify_batch(catalog, img, &refine_bboxes);
            for ((slot, bbox), res) in refine_slots
                .into_iter()
                .zip(refine_bboxes.into_iter())
                .zip(refined.into_iter())
            {
                match res {
                    Ok(c) if c.taxon.is_some() => {
                        out[slot] = Some(classified_to_subject(slot as u32, bbox, Ok(c)));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(
                            "[识别] BirdTrace 精认主体 {slot} 失败，保留 BioCLIP 2 结论: {e}"
                        );
                    }
                }
            }
        }
    }

    out.into_iter()
        .enumerate()
        .map(|(i, item)| {
            item.unwrap_or_else(|| {
                classified_to_subject(
                    i as u32,
                    detections[i].bbox,
                    Err(RecognizeError::ClassificationOutputEmpty),
                )
            })
        })
        .collect()
}

/// 多主体批量分类（含小裁片保护）：
/// - 正常尺寸图片（短边 ≥ `min_crop_short_side * 4`）中，原始框像素短边 `< min_crop_short_side` 的
///   极小裁片跳过 BioCLIP 推理，产出 `failure = Detection`（业务层「主体过小待复核」，不与
///   `Classification` 系统推理异常混淆），避免低像素裁片产出高自信误判；
/// - 极小缩略图本身（如 75×75px）不做像素绝对值拦截，直接正常分类；
/// - 其余合格裁片一次性送入 `classifier.classify_batch`，单框失败不影响其余主体，
///   按原输入顺序合并返回。
fn classify_subjects_batch_guarded(
    classifier: &mut dyn Classifier,
    catalog: &CatalogDb,
    img: &DynamicImage,
    bboxes: &[BBox],
    min_crop_short_side: u32,
) -> Vec<SubjectRecognition> {
    let (img_w, img_h) = (img.width(), img.height());
    let guard_active = min_crop_short_side > 0
        && img_w.min(img_h) >= min_crop_short_side.saturating_mul(4);
    let mut out: Vec<Option<SubjectRecognition>> = (0..bboxes.len()).map(|_| None).collect();
    let mut valid_indices = Vec::with_capacity(bboxes.len());
    let mut valid_bboxes = Vec::with_capacity(bboxes.len());

    for (i, &bbox) in bboxes.iter().enumerate() {
        if guard_active && bioclip::is_crop_too_small(img_w, img_h, bbox, min_crop_short_side) {
            let (cw, ch) = bioclip::crop_pixel_dimensions(img_w, img_h, bbox);
            tracing::debug!(
                "[识别] 主体 {i} 裁片过小 ({cw}×{ch}px < {min_crop_short_side}px)，跳过分类转待复核"
            );
            out[i] = Some(SubjectRecognition {
                index: i as u32,
                bbox,
                taxon: None,
                class_index: None,
                confidence: None,
                candidates: vec![],
                failure: RecognitionFailureStage::Detection,
                source: SubjectSource::Auto,
                verified: false,
            });
        } else {
            valid_indices.push(i);
            valid_bboxes.push(bbox);
        }
    }

    if !valid_bboxes.is_empty() {
        let batch_results = classifier.classify_batch(catalog, img, &valid_bboxes);
        for ((slot, bbox), res) in valid_indices
            .into_iter()
            .zip(valid_bboxes.into_iter())
            .zip(batch_results.into_iter())
        {
            out[slot] = Some(classified_to_subject(slot as u32, bbox, res));
        }
    }

    out.into_iter()
        .enumerate()
        .map(|(i, item)| {
            item.unwrap_or_else(|| {
                classified_to_subject(
                    i as u32,
                    bboxes[i],
                    Err(RecognizeError::ClassificationOutputEmpty),
                )
            })
        })
        .collect()
}

/// 单主体分类（整图兜底路径，仅用全物种 BioCLIP 2，避免非鸟整图触发 BirdTrace 误报）。
/// 按分类器模式分发检测框批量分类。
fn classify_detections_for_mode(
    classifier: &mut dyn Classifier,
    bird_classifier: Option<&mut (dyn Classifier + 'static)>,
    catalog: &CatalogDb,
    img: &DynamicImage,
    detections: &[detect::DetectionResult],
    min_crop_short_side: u32,
    mode: ClassifierMode,
) -> Vec<SubjectRecognition> {
    match mode {
        ClassifierMode::BioClipOnly => {
            let bboxes: Vec<BBox> = detections.iter().map(|d| d.bbox).collect();
            classify_subjects_batch_guarded(classifier, catalog, img, &bboxes, min_crop_short_side)
        }
        ClassifierMode::BirdTraceOnly => {
            let bboxes: Vec<BBox> = detections.iter().map(|d| d.bbox).collect();
            if let Some(bc) = bird_classifier {
                classify_subjects_batch_guarded(bc, catalog, img, &bboxes, min_crop_short_side)
            } else {
                classify_subjects_batch_guarded(
                    classifier,
                    catalog,
                    img,
                    &bboxes,
                    min_crop_short_side,
                )
            }
        }
        ClassifierMode::Auto => classify_detections_batch_guarded(
            classifier,
            bird_classifier,
            catalog,
            img,
            detections,
            min_crop_short_side,
        ),
    }
}

/// 按分类器模式分发单框 / 整图兜底分类。
fn classify_single_for_mode(
    classifier: &mut dyn Classifier,
    bird_classifier: Option<&mut (dyn Classifier + 'static)>,
    catalog: &CatalogDb,
    img: &DynamicImage,
    bbox: BBox,
    index: u32,
    mode: ClassifierMode,
) -> SubjectRecognition {
    match mode {
        ClassifierMode::BioClipOnly => classify_single_subject(classifier, catalog, img, bbox, index),
        ClassifierMode::BirdTraceOnly => {
            if let Some(bc) = bird_classifier {
                classify_single_subject(bc, catalog, img, bbox, index)
            } else {
                classify_single_subject(classifier, catalog, img, bbox, index)
            }
        }
        ClassifierMode::Auto => {
            classify_single_subject_with_bird_refine(classifier, bird_classifier, catalog, img, bbox, index)
        }
    }
}

/// 分类单张图片中指定区域（不含智能鸟类精认；仅供 `BioClipOnly` / `BirdTraceOnly` 及回退调用）。
fn classify_single_subject(
    classifier: &mut dyn Classifier,
    catalog: &CatalogDb,
    img: &DynamicImage,
    bbox: BBox,
    index: u32,
) -> SubjectRecognition {
    let res = classifier.classify(catalog, img, bbox);
    classified_to_subject(index, bbox, res)
}

/// 手动框选 / 对焦点单主体分类：先用 BioCLIP 2 判别全物种；若确认为鸟纲（`Aves`）且
/// BirdTrace 已启用，再用 BirdTrace 精认具体鸟种（失败则保留 BioCLIP 2 结论）。
fn classify_single_subject_with_bird_refine(
    classifier: &mut dyn Classifier,
    bird_classifier: Option<&mut (dyn Classifier + 'static)>,
    catalog: &CatalogDb,
    img: &DynamicImage,
    bbox: BBox,
    index: u32,
) -> SubjectRecognition {
    let base = classify_single_subject(classifier, catalog, img, bbox, index);
    if let Some(bc) = bird_classifier
        && is_bird_taxon(base.taxon.as_ref())
    {
        match bc.classify(catalog, img, bbox) {
            Ok(c) if c.taxon.is_some() => return classified_to_subject(index, bbox, Ok(c)),
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("[识别] BirdTrace 单框精认失败，保留 BioCLIP 2 结论: {e}");
            }
        }
    }
    base
}

fn classified_to_subject(
    index: u32,
    bbox: BBox,
    res: Result<Classified, RecognizeError>,
) -> SubjectRecognition {
    match res {
        Ok(c) => SubjectRecognition {
            index,
            bbox,
            taxon: c.taxon,
            class_index: c.class_index,
            confidence: c.confidence,
            candidates: c.candidates,
            failure: c.failure,
            source: SubjectSource::Auto,
            verified: false,
        },
        Err(e) => {
            tracing::error!("[识别] 主体 {index} 分类错误: {e}");
            SubjectRecognition {
                index,
                bbox,
                taxon: None,
                class_index: None,
                confidence: None,
                candidates: vec![],
                failure: RecognitionFailureStage::Classification,
                source: SubjectSource::Auto,
                verified: false,
            }
        }
    }
}

/// 各主体结论 → 最终 Recognition。
///
/// - 顶层字段恒 = 主主体（subjects[0]），兼容既有展示 / 筛选 / 持久化
/// - 照片状态：任一主体有结论（failure == None）→ Confirmed；
///   所有主体都失败 → NeedsReview(首个失败阶段)；无主体 → Unrecognized(Detection)
fn build_recognition(subjects: Vec<SubjectRecognition>, recognized_at: String) -> Recognition {
    let primary = subjects.first();
    let (status, failure_stage) =
        match subjects.iter().find(|s| s.failure == RecognitionFailureStage::None) {
            Some(_) => (RecognitionStatus::Confirmed, RecognitionFailureStage::None),
            None => match subjects.first() {
                Some(s) => (RecognitionStatus::NeedsReview, s.failure),
                None => (RecognitionStatus::Unrecognized, RecognitionFailureStage::Detection),
            },
        };
    Recognition {
        status,
        taxon: primary.and_then(|s| s.taxon.clone()),
        class_index: primary.and_then(|s| s.class_index),
        confidence: primary.and_then(|s| s.confidence),
        bbox: primary.map(|s| s.bbox),
        candidates: primary.map(|s| s.candidates.clone()).unwrap_or_default(),
        failure_stage,
        recognized_at,
        subjects,
    }
}

fn report_progress(on_progress: Option<&ProgressCallback>, value: f32, stage: &'static str) {
    if let Some(cb) = on_progress {
        cb(RecognitionProgress { value, stage });
    }
}

/// 失败阶段 → (状态, 失败阶段) 推断。
///
/// 与文件顶部「失败阶段 → 状态映射」表保持一致：
/// - 检测无框 → `Unrecognized(Detection)`
/// - 全部成功 → `Confirmed(None)`
/// - 其余（分类/映射/资源异常）→ `NeedsReview(原阶段)`
pub(crate) fn stage_to_status(
    failure_stage: RecognitionFailureStage,
    is_detection_failure: bool,
) -> (RecognitionStatus, RecognitionFailureStage) {
    match failure_stage {
        RecognitionFailureStage::Detection if is_detection_failure => {
            (RecognitionStatus::Unrecognized, RecognitionFailureStage::Detection)
        }
        RecognitionFailureStage::None => {
            (RecognitionStatus::Confirmed, RecognitionFailureStage::None)
        }
        stage => (RecognitionStatus::NeedsReview, stage),
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::{
        ClassifierMode, RecognizeOptions, build_recognition, classify_detections_batch_guarded,
        classify_detections_for_mode, classify_single_for_mode,
        classify_single_subject_with_bird_refine, classify_subjects_batch_guarded,
        cross_validate_subjects, dedup_and_cap_subjects, focus_to_bbox, prune_subjects,
        prune_subjects_with_limit, should_route_direct_to_bird_specialist, stage_to_status,
    };
    use crate::RecognizeError;
    use crate::catalog::CatalogDb;
    use crate::classifier::{Classified, Classifier};
    use crate::detect;
    use photo_domain::{
        BBox, CnLevel, FocusPoint, RecognitionFailureStage, RecognitionStatus, SubjectRecognition,
        SubjectSource, TaxonMatch,
    };

    fn subject_at(index: u32, kind: &str, bbox: BBox) -> SubjectRecognition {
        let ranks = match kind {
            "bird" => vec!["Animalia", "Chordata", "Aves"],
            "plant" => vec!["Plantae", "Tracheophyta", "Magnoliopsida"],
            _ => vec!["", "", ""],
        };
        SubjectRecognition {
            index,
            bbox,
            taxon: (kind != "none").then(|| TaxonMatch {
                taxon_id: None,
                cn_name: String::new(),
                latin_name: format!("{kind}us testus"),
                cn_level: CnLevel::Missing,
                ranks: ranks.iter().map(|s| s.to_string()).collect(),
            }),
            class_index: Some(1),
            confidence: Some(50.0),
            candidates: vec![],
            failure: RecognitionFailureStage::None,
            source: SubjectSource::Auto,
            verified: false,
        }
    }

    fn subject(index: u32, kind: &str) -> SubjectRecognition {
        subject_at(index, kind, BBox::new(0.1, 0.1, 0.4, 0.4))
    }

    #[test]
    fn test_cross_validate_drops_mismatched_and_renumbers() {
        // 三个框：鸟（检测器说 bird，自洽）、植物（检测器说 flower，自洽）、
        // 一朵被误检成鸟的花（检测器说 bird、分类器说是植物 → 丢）
        let subjects = vec![subject(0, "bird"), subject(1, "plant"), subject(2, "plant")];
        let classes = ["bird", "flower", "bird"];
        let kept = cross_validate_subjects(subjects, &classes);
        assert_eq!(kept.len(), 2, "误检框应被丢掉");
        assert_eq!(kept[0].index, 0);
        assert_eq!(kept[1].index, 1, "丢框后序号要重排成连续");
        assert_eq!(kept[0].taxon.as_ref().unwrap().latin_name, "birdus testus");
        assert_eq!(kept[1].taxon.as_ref().unwrap().latin_name, "plantus testus");
    }

    #[test]
    fn test_cross_validate_keeps_unmapped_and_unknown_classes() {
        // 没有物种结论的主体、以及未知粗类名都放行（不拿不确定当证据丢框）
        let subjects = vec![subject(0, "none"), subject(1, "bird")];
        let kept = cross_validate_subjects(subjects, &["plant", "unknown"]);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].index, 0);
        assert_eq!(kept[1].index, 1);
    }

    #[test]
    fn test_cross_validate_can_empty_out() {
        // 全部不自洽 → 空（调用方据此退回整图识别，不丢整张图）
        let subjects = vec![subject(0, "plant"), subject(1, "bird")];
        let kept = cross_validate_subjects(subjects, &["bird", "flower"]);
        assert!(kept.is_empty());
    }

    /// 回归测试：同一位置高分误检框（bird 0.72 实际为植物）与低分真框（flower 0.65 实际为植物）
    /// 重叠时，先交叉验证再跨类去重 → 误检框被丢、低分真框完整保留并重排为 index=0。
    #[test]
    fn test_prune_subjects_cross_validates_before_cross_class_dedup() {
        let false_bird_box = BBox::new(0.10, 0.10, 0.40, 0.40);
        let true_flower_box = BBox::new(0.11, 0.11, 0.41, 0.41);
        assert!(
            detect::iou(&false_bird_box, &true_flower_box) >= detect::DUP_IOU_THRESHOLD,
            "测试前置条件：两框 IoU 必须 ≥ 0.5"
        );
        // 检测按分数降序：[bird 0.72（实为植物）, flower 0.65（实为植物）]
        let subjects = vec![
            subject_at(0, "plant", false_bird_box),
            subject_at(1, "plant", true_flower_box),
        ];
        let kept = prune_subjects(subjects, &["bird", "flower"]);
        assert_eq!(kept.len(), 1, "高分误检框应被交叉验证剔除，低分真框必须保留");
        assert_eq!(kept[0].index, 0);
        assert_eq!(kept[0].bbox, true_flower_box);
        assert_eq!(kept[0].taxon.as_ref().unwrap().latin_name, "plantus testus");
    }

    /// 交叉验证后，两个都自洽的跨类重叠框（如同一只鸟同时出 bird 与 animal）应做跨类去重，
    /// 并且超过 MAX_SUBJECTS（8）的非重叠主体应截断到 8 且序号连续。
    #[test]
    fn test_prune_subjects_dedups_consistent_cross_class_and_caps_at_max() {
        let b1 = BBox::new(0.10, 0.10, 0.40, 0.40);
        let b2 = BBox::new(0.11, 0.11, 0.41, 0.41);
        let subjects = vec![subject_at(0, "bird", b1), subject_at(1, "bird", b2)];
        let kept = prune_subjects(subjects, &["bird", "animal"]);
        assert_eq!(kept.len(), 1, "自洽的跨类重叠框应在交叉验证后去重");
        assert_eq!(kept[0].bbox, b1);

        // 12 个互不重叠的自洽主体 → 截断到 MAX_SUBJECTS(8) 且 index = 0..8
        let mut many = Vec::new();
        for i in 0..12u32 {
            let x = (i % 4) as f32 * 0.22 + 0.02;
            let y = (i / 4) as f32 * 0.28 + 0.02;
            many.push(subject_at(i, "bird", BBox::new(x, y, x + 0.12, y + 0.12)));
        }
        let capped = dedup_and_cap_subjects(many);
        assert_eq!(capped.len(), detect::MAX_SUBJECTS);
        let indices: Vec<u32> = capped.iter().map(|s| s.index).collect();
        assert_eq!(indices, (0..detect::MAX_SUBJECTS as u32).collect::<Vec<_>>());
    }

    /// 对焦点 → ROI 构造：三种形状的尺寸/位置语义与保底下限
    #[test]
    fn test_focus_to_bbox_shapes() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-5;
        // Point：以点为中心、30% 图幅比例的正方形
        let b = focus_to_bbox(&FocusPoint::point(0.5, 0.5));
        assert!(
            approx(b.x1, 0.35) && approx(b.y1, 0.35) && approx(b.x2, 0.65) && approx(b.y2, 0.65)
        );

        // Circle：圆心 + 直径外扩 1.6×（0.2 → 0.32）
        let b = focus_to_bbox(&FocusPoint::circle(0.5, 0.5, 0.2));
        assert!(
            approx(b.x1, 0.34) && approx(b.y1, 0.34) && approx(b.x2, 0.66) && approx(b.y2, 0.66)
        );

        // Rectangle：中心外扩 1.4×，保持纵横比（0.2×0.4 → 0.28×0.56）
        let b = focus_to_bbox(&FocusPoint::rectangle(0.2, 0.3, 0.2, 0.4));
        assert!(
            approx(b.x1, 0.16) && approx(b.y1, 0.22) && approx(b.x2, 0.44) && approx(b.y2, 0.78)
        );
    }

    /// 极小/越界对焦点：保底下限与 0-1 夹紧
    #[test]
    fn test_focus_to_bbox_clamp_and_floor() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-5;
        // 极小圆直径 → 保底 18% 图幅比例
        let b = focus_to_bbox(&FocusPoint::circle(0.5, 0.5, 0.001));
        assert!(
            approx(b.x1, 0.41) && approx(b.y1, 0.41) && approx(b.x2, 0.59) && approx(b.y2, 0.59)
        );

        // 点靠近边缘：负坐标夹到 0，框贴边（BBox::new 逐坐标夹紧）
        let b = focus_to_bbox(&FocusPoint::point(0.05, 0.05));
        assert_eq!((b.x1, b.y1), (0.0, 0.0));
        assert!(approx(b.x2, 0.2));

        // 零尺寸矩形 → 保底下限
        let b = focus_to_bbox(&FocusPoint::rectangle(0.1, 0.1, 0.0, 0.0));
        assert!(approx(b.x2 - b.x1, 0.18));
        assert!(approx(b.y2 - b.y1, 0.18));
    }

    /// 测试失败阶段 → 状态映射的完备性（断言生产函数 stage_to_status；
    /// 生产路径与测试共用同一实现）
    #[test]
    fn test_failure_stage_to_status_mapping() {
        assert_eq!(
            stage_to_status(RecognitionFailureStage::Detection, true),
            (
                RecognitionStatus::Unrecognized,
                RecognitionFailureStage::Detection
            )
        );
        assert_eq!(
            stage_to_status(RecognitionFailureStage::Classification, false),
            (
                RecognitionStatus::NeedsReview,
                RecognitionFailureStage::Classification
            )
        );
        assert_eq!(
            stage_to_status(RecognitionFailureStage::Mapping, false),
            (
                RecognitionStatus::NeedsReview,
                RecognitionFailureStage::Mapping
            )
        );
        assert_eq!(
            stage_to_status(RecognitionFailureStage::Assets, false),
            (
                RecognitionStatus::NeedsReview,
                RecognitionFailureStage::Assets
            )
        );
        assert_eq!(
            stage_to_status(RecognitionFailureStage::None, false),
            (RecognitionStatus::Confirmed, RecognitionFailureStage::None)
        );
    }

    /// 造一个主体（taxon 全空，仅指定失败阶段）
    fn subject_with(failure: RecognitionFailureStage, conf: Option<f32>) -> SubjectRecognition {
        SubjectRecognition {
            index: 0,
            bbox: BBox::new(0.1, 0.1, 0.5, 0.5),
            taxon: None,
            class_index: None,
            confidence: conf,
            candidates: vec![],
            failure,
            source: SubjectSource::Auto,
            verified: false,
        }
    }

    #[test]
    fn test_build_recognition_status_aggregation() {
        // 任一主体有结论 → Confirmed；顶层字段 = 主主体（subjects[0]）
        let r = build_recognition(
            vec![subject_with(RecognitionFailureStage::None, Some(88.0))],
            "t".into(),
        );
        assert_eq!(r.status, RecognitionStatus::Confirmed);
        assert_eq!(r.failure_stage, RecognitionFailureStage::None);
        assert_eq!(r.subjects.len(), 1);
        assert_eq!(r.confidence, Some(88.0));

        // 全部失败 → NeedsReview(首个失败阶段)
        let r = build_recognition(
            vec![subject_with(RecognitionFailureStage::Classification, None)],
            "t".into(),
        );
        assert_eq!(r.status, RecognitionStatus::NeedsReview);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Classification);

        // 多主体混合：一个有结论 → Confirmed，主主体仍是 subjects[0]
        let r = build_recognition(
            vec![
                subject_with(RecognitionFailureStage::None, Some(70.0)),
                subject_with(RecognitionFailureStage::None, Some(80.0)),
            ],
            "t".into(),
        );
        assert_eq!(r.status, RecognitionStatus::Confirmed);
        assert_eq!(r.subjects.len(), 2);
        assert_eq!(r.confidence, Some(70.0), "主主体 = subjects[0] 的置信度");

        // 无主体 → Unrecognized(Detection)
        let r = build_recognition(vec![], "t".into());
        assert_eq!(r.status, RecognitionStatus::Unrecognized);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Detection);
    }

    #[test]
    fn test_recognize_options_effective_max_subjects() {
        let def = RecognizeOptions::default();
        assert_eq!(def.tile_detection, detect::TileDetectionMode::Auto);
        assert_eq!(def.effective_max_subjects(false), 8);
        assert_eq!(def.effective_max_subjects(true), 32);

        // 用户把上限调高到 48 时，切片与非切片都不应向下截断
        let higher = RecognizeOptions {
            max_subjects: 48,
            ..def
        };
        assert_eq!(higher.effective_max_subjects(false), 48);
        assert_eq!(higher.effective_max_subjects(true), 48);

        // 防御：0 保底为 1；切片仍放宽到 32
        let zero = RecognizeOptions {
            max_subjects: 0,
            ..def
        };
        assert_eq!(zero.effective_max_subjects(false), 1);
        assert_eq!(zero.effective_max_subjects(true), 32);
    }

    #[test]
    fn test_prune_subjects_with_limit_relaxes_cap_for_flock() {
        // 36 个互不重叠的群鸟主体：切片放宽到 32 时应保留 32 个且序号连续
        let mut flock = Vec::new();
        let mut classes = Vec::new();
        for i in 0..36u32 {
            let x = (i % 9) as f32 * 0.105 + 0.01;
            let y = (i / 9) as f32 * 0.23 + 0.01;
            flock.push(subject_at(i, "bird", BBox::new(x, y, x + 0.07, y + 0.12)));
            classes.push("bird");
        }
        let kept = prune_subjects_with_limit(flock, &classes, 32);
        assert_eq!(kept.len(), 32);
        let indices: Vec<u32> = kept.iter().map(|s| s.index).collect();
        assert_eq!(indices, (0..32u32).collect::<Vec<_>>());
    }

    struct RecordingClassifier {
        seen_batches: Vec<Vec<BBox>>,
    }

    impl Classifier for RecordingClassifier {
        fn classify(
            &mut self,
            _catalog: &CatalogDb,
            _img: &image::DynamicImage,
            _bbox: BBox,
        ) -> Result<Classified, RecognizeError> {
            unreachable!("guarded 批量路径应调用 classify_batch")
        }

        fn classify_batch(
            &mut self,
            _catalog: &CatalogDb,
            _img: &image::DynamicImage,
            bboxes: &[BBox],
        ) -> Vec<Result<Classified, RecognizeError>> {
            self.seen_batches.push(bboxes.to_vec());
            bboxes
                .iter()
                .enumerate()
                .map(|(i, _)| {
                    Ok(Classified {
                        taxon: Some(TaxonMatch {
                            taxon_id: Some(i as i64 + 1),
                            cn_name: "白鹭".into(),
                            latin_name: "Egretta garzetta".into(),
                            cn_level: CnLevel::Species,
                            ranks: vec!["Animalia".into(), "Chordata".into(), "Aves".into()],
                        }),
                        class_index: Some(i as u32),
                        confidence: Some(72.0),
                        candidates: vec![],
                        failure: RecognitionFailureStage::None,
                    })
                })
                .collect()
        }

        fn backend(&self) -> &'static str {
            "mock"
        }
    }

    #[test]
    fn test_classify_subjects_batch_guarded_skips_tiny_crops_and_preserves_order() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("catalog.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE animal_info (id INTEGER PRIMARY KEY, latin_name TEXT, cn_name TEXT)",
            [],
        )
        .unwrap();
        drop(conn);
        let catalog = CatalogDb::open(&db_path).unwrap();

        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(2048, 1365));
        let ok_1 = BBox::new(0.10, 0.10, 0.25, 0.25); // 307×205 px
        let tiny = BBox::new(0.40, 0.40, 0.41, 0.415); // 20×20 px (< 32px)
        let ok_2 = BBox::new(0.60, 0.60, 0.625, 0.63); // 51×41 px (>= 32px)
        let bboxes = [ok_1, tiny, ok_2];

        let mut clf = RecordingClassifier {
            seen_batches: Vec::new(),
        };
        let subjects = classify_subjects_batch_guarded(&mut clf, &catalog, &img, &bboxes, 32);

        // 仅 2 个合格框走了一次 classify_batch，极小框未送入分类器
        assert_eq!(clf.seen_batches.len(), 1);
        assert_eq!(clf.seen_batches[0], vec![ok_1, ok_2]);

        // 返回顺序与输入完全一致：0=成功, 1=小裁片保护(Detection 业务待复核), 2=成功
        assert_eq!(subjects.len(), 3);
        assert_eq!(subjects[0].failure, RecognitionFailureStage::None);
        assert_eq!(subjects[0].bbox, ok_1);
        assert_eq!(subjects[1].failure, RecognitionFailureStage::Detection);
        assert!(subjects[1].taxon.is_none());
        assert_eq!(subjects[1].bbox, tiny);
        assert_eq!(subjects[2].failure, RecognitionFailureStage::None);
        assert_eq!(subjects[2].bbox, ok_2);

        // 若全部都是极小框：一次都不调 classify_batch，且整张照片落 NeedsReview(Detection)
        let mut clf_all_tiny = RecordingClassifier {
            seen_batches: Vec::new(),
        };
        let only_tiny = classify_subjects_batch_guarded(&mut clf_all_tiny, &catalog, &img, &[tiny], 32);
        assert!(clf_all_tiny.seen_batches.is_empty());
        let rec = build_recognition(only_tiny, "t".into());
        assert_eq!(rec.status, RecognitionStatus::NeedsReview);
        assert_eq!(rec.failure_stage, RecognitionFailureStage::Detection);

        // 极小缩略图源图本身（75×75px < 32×4）不做像素绝对值拦截，正常送入分类
        let thumb_img = image::DynamicImage::ImageRgb8(image::RgbImage::new(75, 75));
        let mut clf_thumb = RecordingClassifier {
            seen_batches: Vec::new(),
        };
        let thumb_box = BBox::new(0.2, 0.2, 0.5, 0.5); // 22×22px
        let thumb_res =
            classify_subjects_batch_guarded(&mut clf_thumb, &catalog, &thumb_img, &[thumb_box], 32);
        assert_eq!(clf_thumb.seen_batches.len(), 1);
        assert_eq!(thumb_res[0].failure, RecognitionFailureStage::None);
    }

    #[test]
    fn test_prune_drops_incidental_foliage_only_when_verified_vertebrate_exists() {
        let bird = subject_at(0, "bird", BBox::new(0.2, 0.2, 0.5, 0.5));
        let leaf = subject_at(1, "plant", BBox::new(0.6, 0.6, 0.8, 0.8));
        let flower = subject_at(2, "plant", BBox::new(0.05, 0.05, 0.18, 0.18));

        // 1) 拍鸟图：经验证的鸟 + 伴生树叶/背景草丛(plant) + 前景花朵 → 剔除伴生植被，保留鸟与花朵
        let bush = subject_at(3, "plant", BBox::new(0.7, 0.1, 0.95, 0.4));
        let kept = prune_subjects(
            vec![bird.clone(), leaf.clone(), bush.clone(), flower.clone()],
            &["bird", "leaf", "plant", "flower"],
        );
        assert_eq!(kept.len(), 2, "伴生树叶与背景草丛应剔除，鸟与花朵应保留");
        assert_eq!(kept[0].taxon.as_ref().unwrap().latin_name, "birdus testus");
        assert_eq!(kept[1].taxon.as_ref().unwrap().latin_name, "plantus testus");
        assert_eq!(kept[1].bbox, flower.bbox);

        // 2) 纯植物图：误检鸟框（实为植物）+ 真植物框 → 交叉验证先丢误检鸟，真植物必须保留
        let false_bird = subject_at(0, "plant", BBox::new(0.2, 0.2, 0.5, 0.5));
        let kept_plant = prune_subjects(vec![false_bird, bush.clone()], &["bird", "plant"]);
        assert_eq!(kept_plant.len(), 1, "误检鸟被交叉验证剔除后，真植物不应被误杀");
        assert_eq!(kept_plant[0].bbox, bush.bbox);
    }

    #[test]
    fn test_dedup_cross_class_drops_strictly_contained_subpart() {
        // 整只鸟（bird）与严格落在其内部的局部鸟头（animal，面积 20%、包含度 100%、IoU=0.2 < 0.5）
        let full = subject_at(0, "bird", BBox::new(0.20, 0.20, 0.60, 0.60));
        let head = subject_at(1, "bird", BBox::new(0.25, 0.22, 0.42, 0.40));
        let kept = prune_subjects(vec![full.clone(), head], &["bird", "animal"]);
        assert_eq!(kept.len(), 1, "严格包含在整鸟框内的跨类局部碎片应合并去重");
        assert_eq!(kept[0].bbox, full.bbox);
    }

    fn temp_empty_catalog() -> (tempfile::TempDir, CatalogDb) {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("catalog.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE animal_info (id INTEGER PRIMARY KEY, latin_name TEXT, cn_name TEXT)",
            [],
        )
        .unwrap();
        drop(conn);
        let catalog = CatalogDb::open(&db_path).unwrap();
        (dir, catalog)
    }

    struct StubClassifier {
        tag: &'static str,
        calls: Vec<BBox>,
        /// 按调用顺序或固定返回的物种类别（"bird" | "plant" | "err"）
        responder: Box<dyn Fn(BBox) -> Result<Classified, RecognizeError> + Send>,
    }

    impl StubClassifier {
        fn fixed(tag: &'static str, kind: &'static str, cn: &'static str, conf: f32) -> Self {
            Self {
                tag,
                calls: Vec::new(),
                responder: Box::new(move |_| {
                    if kind == "err" {
                        return Err(RecognizeError::ClassificationOutputEmpty);
                    }
                    let ranks = if kind == "bird" {
                        vec!["Animalia".into(), "Chordata".into(), "Aves".into()]
                    } else {
                        vec!["Plantae".into(), "Tracheophyta".into(), "Magnoliopsida".into()]
                    };
                    Ok(Classified {
                        taxon: Some(TaxonMatch {
                            taxon_id: None,
                            cn_name: cn.into(),
                            latin_name: format!("{tag} {kind}"),
                            cn_level: CnLevel::Species,
                            ranks,
                        }),
                        class_index: Some(1),
                        confidence: Some(conf),
                        candidates: vec![],
                        failure: RecognitionFailureStage::None,
                    })
                }),
            }
        }
    }

    impl Classifier for StubClassifier {
        fn classify(
            &mut self,
            _catalog: &CatalogDb,
            _img: &image::DynamicImage,
            bbox: BBox,
        ) -> Result<Classified, RecognizeError> {
            self.calls.push(bbox);
            (self.responder)(bbox)
        }

        fn classify_batch(
            &mut self,
            catalog: &CatalogDb,
            img: &image::DynamicImage,
            bboxes: &[BBox],
        ) -> Vec<Result<Classified, RecognizeError>> {
            bboxes
                .iter()
                .map(|&b| self.classify(catalog, img, b))
                .collect()
        }

        fn backend(&self) -> &'static str {
            self.tag
        }
    }

    #[test]
    fn test_bird_specialist_routing_direct_gate_refine_and_false_bird_protection() {
        let (_dir, catalog) = temp_empty_catalog();
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(1000, 1000));

        let clean_bird = BBox::new(0.05, 0.05, 0.25, 0.25);
        let low_score_bird = BBox::new(0.35, 0.05, 0.55, 0.25);
        let conflict_false_bird = BBox::new(0.65, 0.05, 0.85, 0.25);
        let real_flower = BBox::new(0.66, 0.06, 0.86, 0.26);

        let dets = vec![
            detect::DetectionResult {
                bbox: clean_bird,
                raw_score: 0.72,
                class_name: "bird",
            },
            detect::DetectionResult {
                bbox: low_score_bird,
                raw_score: 0.31, // < 0.40：先 BioCLIP 门控，确认为鸟后再 BirdTrace 精认
                class_name: "bird",
            },
            detect::DetectionResult {
                bbox: conflict_false_bird,
                raw_score: 0.65, // 与 flower 高度重叠：先 BioCLIP 裁定，不得直通 BirdTrace
                class_name: "bird",
            },
            detect::DetectionResult {
                bbox: real_flower,
                raw_score: 0.60,
                class_name: "flower",
            },
        ];

        assert!(should_route_direct_to_bird_specialist(&dets, 0));
        assert!(!should_route_direct_to_bird_specialist(&dets, 1));
        assert!(!should_route_direct_to_bird_specialist(&dets, 2));
        assert!(!should_route_direct_to_bird_specialist(&dets, 3));

        // BioCLIP：low_score_bird 判为鸟（Aves），conflict_false_bird / real_flower 判为植物（Plantae）
        let mut bioclip = StubClassifier {
            tag: "bioclip",
            calls: Vec::new(),
            responder: Box::new(move |b| {
                let is_low_bird = (b.x1 - low_score_bird.x1).abs() < 1e-4;
                let (cn, ranks) = if is_low_bird {
                    (
                        "山麻雀",
                        vec!["Animalia".into(), "Chordata".into(), "Aves".into()],
                    )
                } else {
                    (
                        "月季",
                        vec!["Plantae".into(), "Tracheophyta".into(), "Magnoliopsida".into()],
                    )
                };
                Ok(Classified {
                    taxon: Some(TaxonMatch {
                        taxon_id: None,
                        cn_name: cn.into(),
                        latin_name: if is_low_bird {
                            "Passer rutilans".into()
                        } else {
                            "Rosa chinensis".into()
                        },
                        cn_level: CnLevel::Species,
                        ranks,
                    }),
                    class_index: Some(1),
                    confidence: Some(71.0),
                    candidates: vec![],
                    failure: RecognitionFailureStage::None,
                })
            }),
        };
        let mut birdtrace = StubClassifier::fixed("birdtrace", "bird", "麻雀", 98.5);

        let classified = classify_detections_batch_guarded(
            &mut bioclip,
            Some(&mut birdtrace),
            &catalog,
            &img,
            &dets,
            32,
        );

        // clean_bird 直通 BirdTrace（不耗 BioCLIP）
        assert!(!bioclip.calls.contains(&clean_bird));
        assert!(birdtrace.calls.contains(&clean_bird));
        assert_eq!(classified[0].taxon.as_ref().unwrap().cn_name, "麻雀");

        // low_score_bird 先走 BioCLIP 确认是鸟，再由 BirdTrace 精认成「麻雀 98.5%」
        assert!(bioclip.calls.contains(&low_score_bird));
        assert!(birdtrace.calls.contains(&low_score_bird));
        assert_eq!(classified[1].taxon.as_ref().unwrap().cn_name, "麻雀");
        assert_eq!(classified[1].confidence, Some(98.5));

        // conflict_false_bird 被 BioCLIP 识破为植物，绝不送 BirdTrace；再经交叉验证剔除，保留真花
        assert!(bioclip.calls.contains(&conflict_false_bird));
        assert!(!birdtrace.calls.contains(&conflict_false_bird));
        assert!(!birdtrace.calls.contains(&real_flower));
        let det_classes: Vec<&str> = dets.iter().map(|d| d.class_name).collect();
        let pruned = prune_subjects(classified, &det_classes);
        assert_eq!(pruned.len(), 3, "两只真鸟 + 一朵真花应保留，误检鸟框应被交叉验证剔除");
        assert_eq!(pruned[2].taxon.as_ref().unwrap().cn_name, "月季");
    }

    #[test]
    fn test_bird_specialist_runtime_error_falls_back_to_bioclip() {
        let (_dir, catalog) = temp_empty_catalog();
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(1000, 1000));
        let bbox = BBox::new(0.1, 0.1, 0.4, 0.4);
        let dets = vec![detect::DetectionResult {
            bbox,
            raw_score: 0.85,
            class_name: "bird",
        }];
        let mut bioclip = StubClassifier::fixed("bioclip", "bird", "白鹭", 72.0);
        let mut broken_bt = StubClassifier::fixed("birdtrace", "err", "", 0.0);

        let res = classify_detections_batch_guarded(
            &mut bioclip,
            Some(&mut broken_bt),
            &catalog,
            &img,
            &dets,
            32,
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].failure, RecognitionFailureStage::None);
        assert_eq!(res[0].taxon.as_ref().unwrap().cn_name, "白鹭");
        assert_eq!(bioclip.calls, vec![bbox]);
    }

    #[test]
    fn test_single_subject_with_bird_refine_only_refines_aves() {
        let (_dir, catalog) = temp_empty_catalog();
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(600, 600));
        let bbox = BBox::new(0.2, 0.2, 0.6, 0.6);

        let mut bio_bird = StubClassifier::fixed("bioclip", "bird", "山麻雀", 71.0);
        let mut bt = StubClassifier::fixed("birdtrace", "bird", "麻雀", 99.0);
        let s_bird = classify_single_subject_with_bird_refine(
            &mut bio_bird,
            Some(&mut bt),
            &catalog,
            &img,
            bbox,
            0,
        );
        assert_eq!(s_bird.taxon.as_ref().unwrap().cn_name, "麻雀");
        assert_eq!(bt.calls.len(), 1);

        let mut bio_plant = StubClassifier::fixed("bioclip", "plant", "月季", 74.0);
        let mut bt2 = StubClassifier::fixed("birdtrace", "bird", "麻雀", 99.0);
        let s_plant = classify_single_subject_with_bird_refine(
            &mut bio_plant,
            Some(&mut bt2),
            &catalog,
            &img,
            bbox,
            0,
        );
        assert_eq!(s_plant.taxon.as_ref().unwrap().cn_name, "月季");
        assert!(bt2.calls.is_empty(), "非鸟手动框选绝不能调用 BirdTrace");
    }

    #[test]
    fn test_direct_birdtrace_low_confidence_is_verified_by_bioclip() {
        let (_dir, catalog) = temp_empty_catalog();
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(1000, 1000));
        let fake_leaf_bird = BBox::new(0.1, 0.1, 0.3, 0.3);
        let real_distant_bird = BBox::new(0.5, 0.5, 0.7, 0.7);

        let dets = vec![
            detect::DetectionResult {
                bbox: fake_leaf_bird,
                raw_score: 0.62, // 高分误检鸟框（树叶）
                class_name: "bird",
            },
            detect::DetectionResult {
                bbox: real_distant_bird,
                raw_score: 0.65, // 高分真鸟框，但 BirdTrace 仅给 45%
                class_name: "bird",
            },
        ];

        // BirdTrace 对两框都只给 45% (< 70%)
        let mut bt = StubClassifier::fixed("birdtrace", "bird", "大斑啄木鸟", 45.0);
        // BioCLIP 判 fake_leaf_bird 为银杏(Plantae)，判 real_distant_bird 为鸟(Aves)
        let mut bio = StubClassifier {
            tag: "bioclip",
            calls: Vec::new(),
            responder: Box::new(move |b| {
                let is_real = (b.x1 - real_distant_bird.x1).abs() < 1e-4;
                Ok(Classified {
                    taxon: Some(TaxonMatch {
                        taxon_id: None,
                        cn_name: if is_real { "麻雀".into() } else { "银杏".into() },
                        latin_name: if is_real {
                            "Passer montanus".into()
                        } else {
                            "Ginkgo biloba".into()
                        },
                        cn_level: CnLevel::Species,
                        ranks: if is_real {
                            vec!["Animalia".into(), "Chordata".into(), "Aves".into()]
                        } else {
                            vec!["Plantae".into(), "Tracheophyta".into(), "Ginkgoopsida".into()]
                        },
                    }),
                    class_index: Some(1),
                    confidence: Some(72.0),
                    candidates: vec![],
                    failure: RecognitionFailureStage::None,
                })
            }),
        };

        let classified = classify_detections_batch_guarded(
            &mut bio,
            Some(&mut bt),
            &catalog,
            &img,
            &dets,
            32,
        );
        // 两框因 BirdTrace < 70% 都补跑了 BioCLIP 核验
        assert_eq!(bio.calls.len(), 2);
        // fake_leaf_bird 被替换为银杏，随后被交叉验证剔除
        assert_eq!(classified[0].taxon.as_ref().unwrap().cn_name, "银杏");
        // real_distant_bird 经 BioCLIP 确认为 Aves，保留 BirdTrace 精认结论
        assert_eq!(classified[1].taxon.as_ref().unwrap().cn_name, "大斑啄木鸟");

        let pruned = prune_subjects(classified, &["bird", "bird"]);
        assert_eq!(pruned.len(), 1, "树叶误检鸟框必须被交叉验证剔除");
        assert_eq!(pruned[0].bbox, real_distant_bird);
    }

    #[test]
    fn test_classifier_mode_routing_controls_single_and_batch_dispatch() {
        let (_dir, catalog) = temp_empty_catalog();
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::new(800, 600));
        let bbox = BBox::new(0.2, 0.2, 0.6, 0.6);
        let dets = vec![detect::DetectionResult {
            bbox,
            raw_score: 0.45,
            class_name: "bird",
        }];

        // BioClipOnly：即使提供 bird_classifier 也不走 BirdTrace
        let mut bio1 = StubClassifier::fixed("bioclip", "bird", "山麻雀", 71.0);
        let mut bt1 = StubClassifier::fixed("birdtrace", "bird", "麻雀", 99.0);
        let single_bio = classify_single_for_mode(
            &mut bio1,
            Some(&mut bt1),
            &catalog,
            &img,
            bbox,
            0,
            ClassifierMode::BioClipOnly,
        );
        assert_eq!(single_bio.taxon.as_ref().unwrap().cn_name, "山麻雀");
        assert!(bt1.calls.is_empty());

        let batch_bio = classify_detections_for_mode(
            &mut bio1,
            Some(&mut bt1),
            &catalog,
            &img,
            &dets,
            32,
            ClassifierMode::BioClipOnly,
        );
        assert_eq!(batch_bio[0].taxon.as_ref().unwrap().cn_name, "山麻雀");

        // BirdTraceOnly：直走 BirdTrace，不经过 BioCLIP（含低分鸟框与非鸟框）
        let mut bio2 = StubClassifier::fixed("bioclip", "plant", "银杏", 75.0);
        let mut bt2 = StubClassifier::fixed("birdtrace", "bird", "蛎鹬", 99.5);
        let single_bt = classify_single_for_mode(
            &mut bio2,
            Some(&mut bt2),
            &catalog,
            &img,
            bbox,
            0,
            ClassifierMode::BirdTraceOnly,
        );
        assert_eq!(single_bt.taxon.as_ref().unwrap().cn_name, "蛎鹬");
        assert!(bio2.calls.is_empty(), "BirdTraceOnly 不应调用 BioCLIP");
        assert_eq!(bt2.calls, vec![bbox]);

        let batch_bt = classify_detections_for_mode(
            &mut bio2,
            Some(&mut bt2),
            &catalog,
            &img,
            &dets,
            32,
            ClassifierMode::BirdTraceOnly,
        );
        assert_eq!(batch_bt[0].taxon.as_ref().unwrap().cn_name, "蛎鹬");
        assert!(bio2.calls.is_empty());
    }
}
