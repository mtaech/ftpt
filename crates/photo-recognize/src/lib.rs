//! 物种识别：YOLO 检测 → BioCLIP 全物种零样本分类 → 名录补充（全同步）。
//!
//! 管线语义与持久化格式见 `docs/adr/0002-folder-central-db.md`、
//! `docs/adr/0003-recognition-subsystem.md`；领域类型定义在 `photo-domain`。
//!
//! ## 实现说明
//!
//! - 候选列表中的未映射项 `taxon=None` 也保留（不跳过）
//! - 输入源解析：统一委托 `photo_engine::thumbnail::decode_image_for_recognition` /
//!   `decode_bytes_for_recognition`（含 JPEG 快路径、RAW 内嵌 ≥640px 优先、EXIF 旋正）
//! - 预处理/后处理常数与模型元数据一致
//!
//! ## 识别库表级边界契约
//!
//! `photo-engine` 的 `data.db`（SQLite 库）内含三表：
//!
//! | 表 | 性质 | 内容 |
//! |---|---|---|
//! | `exif_cache` | **缓存** | EXIF 元数据（可从源文件重算，可清） |
//! | `recognition` | **真相** | 识别结果（不可当缓存清） |
//!
//! 本 crate **不直接读写 `data.db`**——recognition 表的写入/读取由 `photo-engine`
//! 的 `FolderDb` 模块完成，本 crate 只负责计算 `Recognition` 值对象。

mod bioclip;
mod birdtrace;
mod catalog;
mod classifier;
mod detect;
mod pipeline;
pub mod evaluation;

use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
use ort::ep;
use ort::session::Session;

use photo_domain::{BBox, Capture, FocusPoint, Recognition};

pub use bioclip::{
    BioClipAssets, BioClipClassifier, CHINA_PROVINCES, DEFAULT_CONTEXT_PAD_RATIO,
    DEFAULT_MIN_CROP_SHORT_SIDE, RegionFilter, build_region_filter, crop_pixel_dimensions,
    expand_bbox_with_context, is_crop_too_small, MODEL_FILE as BIOCLIP_MODEL_FILE,
};
pub use birdtrace::{
    BirdTraceClassifier, BirdTraceEntry, BirdTraceMap, BirdTraceRegionMode,
    DEFAULT_SQUARE_PAD_SCALE, MAP_FILE as BIRDTRACE_MAP_FILE, MODEL_FILE as BIRDTRACE_MODEL_FILE,
    NON_CHINA_LOGIT_PENALTY, build_birdtrace_region_mode, crop_square_context, rank_logits,
};
pub use catalog::CatalogDb;
pub use classifier::{Classified, Classifier};
pub use detect::{
    BIRD_MODEL_FILE, DEFAULT_TILE_OVERLAP, DetectionResult, TileDetectionMode, TileRect,
    TileTriggerInput, choose_tile_grid, choose_tile_grid_for, generate_tile_grid,
    map_tile_bbox_to_full,
};
pub use pipeline::{
    ClassifierMode, ProgressCallback, RecognitionProgress, RecognizeInput, RecognizeMode,
    RecognizeOptions,
};

// ---------------------------------------------------------------------------
// RecognizeError
// ---------------------------------------------------------------------------

/// 识别系统错误（仅系统级故障，非业务失败）。
///
/// 业务失败（检测无框、分类异常、映射失败）体现在 `Recognition.status`。
#[derive(Debug, thiserror::Error)]
pub enum RecognizeError {
    /// IO 操作失败
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    /// ONNX Runtime 错误
    #[error("ONNX Runtime 错误: {0}")]
    Ort(#[from] ort::Error),

    /// 名录库访问错误
    #[error("名录库错误: {0}")]
    Catalog(#[from] rusqlite::Error),

    /// 图片解码错误
    #[error("图片错误: {0}")]
    Image(#[from] image::ImageError),

    /// 模型文件加载失败
    #[error("模型加载失败: {0}")]
    ModelLoad(String),

    /// 分类器输出为空
    #[error("分类输出为空")]
    ClassificationOutputEmpty,

    /// RAW 预览提取失败
    #[error("RAW 预览提取失败: {0}")]
    RawPreview(String),

    /// 识别资产（标签 / 中文名表 / VERSION）JSON 解析失败
    #[error("识别资产 JSON 错误: {0}")]
    Json(#[from] serde_json::Error),
}

/// 推理后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    DirectML,
    Cpu,
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Backend::DirectML => write!(f, "DirectML"),
            Backend::Cpu => write!(f, "CPU"),
        }
    }
}
// ---------------------------------------------------------------------------
// Recognizer
// ---------------------------------------------------------------------------

/// 识别器：持有主体检测 Session、BioCLIP 分类后端 + 名录库连接。
///
/// 示例：
/// ```no_run
/// use photo_recognize::Recognizer;
///
/// let recognizer = Recognizer::new(
///     &std::path::Path::new("./models"),
///     &std::path::Path::new("./data/bird_catalog.db"),
/// ).unwrap();
/// ```
pub struct Recognizer {
    detection_session: Session,
    /// 可选专职鸟类/哺乳动物高召回检测 Session（`bird_det.onnx` = YOLO11s COCO）；
    /// 缺失时优雅降级仅用 `org_det.onnx`。
    bird_detection_session: Option<Session>,
    /// 物种分类后端：分类 + 落到物种（BioCLIP，见 classifier.rs / bioclip.rs）
    classifier: Box<dyn Classifier>,
    /// 可选专职鸟类分类后端（BirdTrace-FastViT-MA36-10K：`birdtrace.onnx` + `birdtrace_map.json`）；
    /// 仅承接经检测器确认或 BioCLIP 验证为鸟纲的主体框，缺失时优雅降级全走 BioCLIP 2。
    bird_classifier: Option<Box<dyn Classifier>>,
    catalog: CatalogDb,
    /// 检测模型（org_det）的 ONNX Runtime 执行提供程序（Windows 优先 DirectML，失败回退 CPU）
    detection_backend: Backend,
    /// 专职鸟类检测模型（bird_det）的 ONNX Runtime 执行提供程序（未加载时为 None）
    bird_detection_backend: Option<Backend>,
    /// 分类模型（bioclip2_model_int8）的 ONNX Runtime 执行提供程序（int8 量化模型固定走 CPU）
    classifier_execution_backend: Backend,
    /// 专职鸟类分类模型（birdtrace.onnx，FP32）的 ONNX Runtime 执行提供程序（未加载时为 None）
    bird_classifier_execution_backend: Option<Backend>,
}

impl Recognizer {
    /// 创建识别器。
    ///
    /// # 参数
    /// - `models_dir`: 模型目录（`org_det.onnx`、`bioclip2_model_int8.onnx`）
    /// - `catalog_db`: 名录库 `bird_catalog.db` 路径
    ///
    /// # 模型路径约定（便携模式）
    /// 默认路径相对于 exe 所在目录：`exe_dir/models/` + `exe_dir/data/bird_catalog.db`；
    /// BioCLIP 的名录子集资产在名录库同级的 `taxon/`（`exe_dir/data/taxon/`）。
    /// 调用方可通过参数注入任意路径（测试用临时目录等）。
    ///
    /// # 执行提供程序
    /// - Windows: DirectML → 失败回退 CPU 并 `tracing::warn` 记录原因
    /// - 非 Windows: CPU
    pub fn new(models_dir: &Path, catalog_db: &Path) -> Result<Self, RecognizeError> {
        Self::with_region(models_dir, catalog_db, "")
    }

    /// 创建识别器并启用地区过滤。
    ///
    /// `region` 为空串 = 全国（不过滤，与 [`Recognizer::new`] 一致）；否则为省级
    /// 行政区名称（见 [`crate::CHINA_PROVINCES`]）。地区过滤通过轻量列掩码在 top-k
    /// 筛选阶段跳过外省鸟种（非鸟标签与无地区数据的鸟种恒不过滤），不拷贝矩阵、
    /// 不改变 `class_index` 原始列号。后续可通过 [`Recognizer::set_region`] 原地热切换。
    pub fn with_region(
        models_dir: &Path,
        catalog_db: &Path,
        region: &str,
    ) -> Result<Self, RecognizeError> {
        let detector_path = models_dir.join(detect::MODEL_FILE);

        if !detector_path.exists() {
            return Err(RecognizeError::ModelLoad(format!(
                "检测模型文件不存在: {}。请将 org_det.onnx 放入 models/ 目录",
                detector_path.display()
            )));
        }
        let (detection_session, detection_backend) = load_model(&detector_path)?;

        // 可选专职鸟/哺乳动物检测模型（YOLO11s COCO）：存在则加载与 org_det 融合；缺失时仅用 org_det
        let bird_detector_path = models_dir.join(detect::BIRD_MODEL_FILE);
        let (bird_detection_session, bird_detection_backend) = if bird_detector_path.exists() {
            let (sess, backend) = load_model(&bird_detector_path)?;
            tracing::info!(
                "专职鸟类检测模型已启用 ({backend}): {}",
                bird_detector_path.display()
            );
            (Some(sess), Some(backend))
        } else {
            tracing::warn!(
                "未找到专职鸟类检测模型 {}，将仅使用 org_det.onnx 通用检测（群鸟召回可能下降）",
                bird_detector_path.display()
            );
            (None, None)
        };

        let catalog = CatalogDb::open(catalog_db)?;

        let model = models_dir.join(bioclip::MODEL_FILE);
        if !model.exists() {
            return Err(RecognizeError::ModelLoad(format!(
                "BioCLIP 模型文件不存在: {}。请把 bioclip2_model_int8.onnx 放入 models/ 目录",
                model.display()
            )));
        }
        // 名录子集资产与名录库同级：<data_root>/data/taxon/
        let taxon_dir = catalog_db
            .parent()
            .map(|d| d.join("taxon"))
            .unwrap_or_else(|| PathBuf::from("taxon"));
        let assets = BioClipAssets::load(&taxon_dir)?;
        tracing::info!(
            "BioCLIP 名录子集: {} 类（{}）",
            assets.label_count(),
            taxon_dir.display()
        );
        // bioclip2_model_int8.onnx 为 int8 量化 ViT：刻意运行在 CPU EP 上（DirectML 对
        // int8 动态量化算子常回退 CPU 并引入频繁宿主/设备拷贝），显式限制 intra_threads
        // 留出核心给前台 UI 与后台解码。
        let session = load_cpu_model(&model)?;
        let classifier_execution_backend = Backend::Cpu;
        let classifier: Box<dyn Classifier> =
            Box::new(BioClipClassifier::with_region(session, assets, region));

        // 可选专职鸟类分类后端（BirdTrace-FastViT-MA36-10K，FP32）：
        // 仅当 models/birdtrace.onnx 与 data/taxon/birdtrace_map.json 均存在时加载；
        // 缺失或加载失败时优雅降级全走 BioCLIP 2，绝不阻断全物种识别。
        let birdtrace_model_path = models_dir.join(birdtrace::MODEL_FILE);
        let birdtrace_map_path = taxon_dir.join(birdtrace::MAP_FILE);
        let (bird_classifier, bird_classifier_execution_backend): (
            Option<Box<dyn Classifier>>,
            Option<Backend>,
        ) = if birdtrace_model_path.exists() && birdtrace_map_path.exists() {
            match load_model(&birdtrace_model_path).and_then(|(bt_sess, bt_backend)| {
                BirdTraceClassifier::with_region(bt_sess, &taxon_dir, region)
                    .map(|bt| (bt, bt_backend))
            }) {
                Ok((bt, bt_backend)) => {
                    tracing::info!(
                        "专职鸟类分类模型已启用 ({bt_backend}，{} 类): {}",
                        bt.class_count(),
                        birdtrace_model_path.display()
                    );
                    (Some(Box::new(bt)), Some(bt_backend))
                }
                Err(e) => {
                    tracing::warn!(
                        "专职鸟类分类模型加载失败，将降级仅用 BioCLIP 2: {} — {e}",
                        birdtrace_model_path.display()
                    );
                    (None, None)
                }
            }
        } else if birdtrace_model_path.exists() {
            tracing::warn!(
                "检测到 {} 但缺少映射表 {}，专职鸟类分类未启用（将降级仅用 BioCLIP 2）",
                birdtrace_model_path.display(),
                birdtrace_map_path.display()
            );
            (None, None)
        } else {
            tracing::info!(
                "未检测到可选专职鸟类分类模型 {}，全部物种使用 BioCLIP 2",
                birdtrace_model_path.display()
            );
            (None, None)
        };

        tracing::info!(
            "识别器初始化完成，识别后端: {}，专职鸟分: {:?}({:?})，检测执行后端: {}，专职鸟检: {:?}，分类执行后端: {}（CPU intra_threads={}）",
            classifier.backend(),
            bird_classifier.as_ref().map(|c| c.backend()),
            bird_classifier_execution_backend,
            detection_backend,
            bird_detection_backend,
            classifier_execution_backend,
            cpu_intra_threads()
        );

        Ok(Self {
            detection_session,
            bird_detection_session,
            classifier,
            bird_classifier,
            catalog,
            detection_backend,
            bird_detection_backend,
            classifier_execution_backend,
            bird_classifier_execution_backend,
        })
    }

    /// 当前识别后端标识（恒为 `"bioclip"`），诊断与状态栏用。
    pub fn classifier_backend(&self) -> &'static str {
        self.classifier.backend()
    }

    /// 当前识别是否启用了地区过滤（诊断/状态栏/冒烟用）。
    pub fn region_filter_active(&self) -> bool {
        self.classifier.region_filter_active()
            || self
                .bird_classifier
                .as_ref()
                .is_some_and(|c| c.region_filter_active())
    }

    /// 原地热切换地区过滤（<1ms），无需卸载重载 ONNX Session 或 npy。
    ///
    /// 同步刷新 BioCLIP 与可选 BirdTrace 后端；空串切回全国（关闭过滤）；
    /// 返回切换后地区过滤是否生效。
    pub fn set_region(&mut self, region: &str) -> bool {
        let bio = self.classifier.set_region(region);
        let bird = self
            .bird_classifier
            .as_mut()
            .is_some_and(|c| c.set_region(region));
        bio || bird
    }

    /// 当前识别后端的资产版本（class_index 的语义依赖它），无版本信息时为 None。
    pub fn asset_version(&self) -> Option<String> {
        self.classifier.asset_version()
    }

    /// 统一识别入口（默认 [`RecognizeOptions`]）：支持 Capture / 缓存派生字节 / 预解码图像与自动 / 焦点 / 手动框选模式。
    ///
    /// 业务失败体现在 `Recognition.status`，`Err` 仅用于模型/库不可用等系统性故障。
    pub fn recognize_input(
        &mut self,
        input: RecognizeInput<'_>,
        mode: RecognizeMode,
        on_progress: Option<&ProgressCallback>,
    ) -> Result<Recognition, RecognizeError> {
        self.recognize_input_with_options(input, mode, RecognizeOptions::default(), on_progress)
    }

    /// 带显式 [`RecognizeOptions`] 的统一识别入口：透传切片模式、主体上限与小裁片保护阈值。
    pub fn recognize_input_with_options(
        &mut self,
        input: RecognizeInput<'_>,
        mode: RecognizeMode,
        options: RecognizeOptions,
        on_progress: Option<&ProgressCallback>,
    ) -> Result<Recognition, RecognizeError> {
        pipeline::recognize_input_with_options(
            &mut self.detection_session,
            self.bird_detection_session.as_mut(),
            &mut *self.classifier,
            self.bird_classifier.as_deref_mut(),
            &self.catalog,
            input,
            mode,
            options,
            on_progress,
        )
    }

    /// 单张全管线识别（[`Recognizer::recognize_input`] 的薄封装）。
    ///
    /// `focus_override`：相机对焦点（`Some` = 跳过检测用对焦点 ROI 直接分类；`None` = 全图检测）。
    pub fn recognize(
        &mut self,
        capture: &Capture,
        focus_override: Option<FocusPoint>,
        on_progress: Option<&ProgressCallback>,
    ) -> Result<Recognition, RecognizeError> {
        self.recognize_input(
            RecognizeInput::Capture(capture),
            RecognizeMode::Auto { focus_override },
            on_progress,
        )
    }

    /// 手动框选区域识别（[`Recognizer::recognize_input`] 的薄封装）。
    ///
    /// 跳过检测，直接对用户给的 `bbox`（归一化 0–1 坐标）分类 + 名录映射。
    pub fn recognize_region(
        &mut self,
        capture: &Capture,
        bbox: BBox,
        on_progress: Option<&ProgressCallback>,
    ) -> Result<Recognition, RecognizeError> {
        self.recognize_input(
            RecognizeInput::Capture(capture),
            RecognizeMode::Region(bbox),
            on_progress,
        )
    }

    /// 返回检测模型当前使用的推理执行后端（向后兼容接口，等价于 [`Self::detection_backend`]）。
    pub fn backend(&self) -> Backend {
        self.detection_backend
    }

    /// 返回检测模型（`org_det.onnx`）的推理执行后端。
    pub fn detection_backend(&self) -> Backend {
        self.detection_backend
    }

    /// 专职鸟类/哺乳动物检测模型（`bird_det.onnx`）是否已启用。
    pub fn bird_detector_active(&self) -> bool {
        self.bird_detection_session.is_some()
    }

    /// 返回专职鸟类检测模型（`bird_det.onnx`）的执行后端（未加载时为 `None`）。
    pub fn bird_detection_backend(&self) -> Option<Backend> {
        self.bird_detection_backend
    }

    /// 返回分类模型（`bioclip2_model_int8.onnx`）的推理执行后端。
    pub fn classifier_execution_backend(&self) -> Backend {
        self.classifier_execution_backend
    }

    /// 专职鸟类分类模型（`birdtrace.onnx`）是否已启用。
    pub fn bird_classifier_active(&self) -> bool {
        self.bird_classifier.is_some()
    }

    /// 返回专职鸟类分类后端标识（启用时为 `Some("birdtrace")`，未启用时为 `None`）。
    pub fn bird_classifier_backend(&self) -> Option<&'static str> {
        self.bird_classifier.as_ref().map(|c| c.backend())
    }

    /// 返回专职鸟类分类模型（`birdtrace.onnx`）的执行后端（未加载时为 `None`）。
    pub fn bird_classifier_execution_backend(&self) -> Option<Backend> {
        self.bird_classifier_execution_backend
    }
}

// ---------------------------------------------------------------------------
// 模型加载
// ---------------------------------------------------------------------------

/// 计算 CPU ONNX Session 的 intra-op 线程数：留一半核心给前台 UI 与并发解码，范围 `[2, 8]`。
fn cpu_intra_threads() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 2).clamp(2, 8)
}

/// 进程级全局 ONNX Runtime 环境（`ort 2.0.0-rc.15` 起 `Session::builder(&env)` 必须显式传入 `&Environment`，
/// 且同一进程只允许创建一次 `Environment`，因此常驻 `OnceLock` 供多次加载与测试复用）。
pub(crate) fn ort_environment() -> Result<&'static ort::environment::Environment, RecognizeError> {
    static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    match ENV.get_or_init(|| {
        ort::init()
            .with_name("photo-recognize")
            .build()
            .map_err(|e| format!("ONNX Runtime 环境初始化失败: {e}"))
    }) {
        Ok(env) => Ok(env),
        Err(msg) => Err(RecognizeError::ModelLoad(msg.clone())),
    }
}

/// CPU Session 加载：显式配置 `intra_threads`，避免识别期间吃满全部核心导致前台卡顿。
fn load_cpu_model(path: &Path) -> Result<Session, RecognizeError> {
    let env = ort_environment()?;
    let threads = cpu_intra_threads();
    let session = Session::builder(env)?
        .with_intra_threads(threads)
        .map_err(|e| {
            RecognizeError::ModelLoad(format!(
                "CPU session 线程配置失败 ({}, intra_threads={threads}): {e}",
                path.display()
            ))
        })?
        .commit_from_file(path)
        .map_err(|e| {
            RecognizeError::ModelLoad(format!("CPU session 创建失败 ({}): {e}", path.display()))
        })?;
    tracing::info!(
        "模型加载成功 (CPU, intra_threads={threads}): {}",
        path.display()
    );
    Ok(session)
}

/// 加载 ONNX 检测模型，返回 session 与实际使用的推理后端。
fn load_model(path: &Path) -> Result<(Session, Backend), RecognizeError> {
    #[cfg(target_os = "windows")]
    {
        let env = ort_environment()?;
        // Windows: 先试 DirectML，失败回退 CPU
        // HighPerformance = DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE：
        // 双显卡机型（核显 + N 卡独显）上让 Windows 把 DirectML 设备绑到独显，
        // 否则默认可能落在核显（如 Radeon 780M）上
        match (|| -> Result<_, ort::Error> {
            let builder = Session::builder(env)?;
            let mut builder = builder.with_execution_providers([ep::DirectML::default()
                .with_performance_preference(ep::directml::PerformancePreference::HighPerformance)
                .build()])?;
            builder.commit_from_file(path)
        })() {
            Ok(session) => {
                tracing::info!("模型加载成功 (DirectML): {}", path.display());
                return Ok((session, Backend::DirectML));
            }
            Err(e) => {
                tracing::warn!(
                    "DirectML 创建 session 失败，回退 CPU: {} — {e}",
                    path.display()
                );
            }
        }
    }

    // CPU 加载（Windows 回退 + 非 Windows 默认）
    let session = load_cpu_model(path)?;
    Ok((session, Backend::Cpu))
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{BBox, ImageFormat, RecognitionFailureStage, RecognitionStatus, SourceFile};
    use std::path::PathBuf;

    /// 常驻缓存的前提：识别器要能跨到后台执行器线程（photo-ui 的
    /// SharedRecognizer 把它放进 Arc<Mutex<..>> 后 move 进 background_executor）。
    #[test]
    fn test_recognizer_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Recognizer>();
    }

    /// 验证失败阶段 → 识别状态的映射表
    #[test]
    fn test_failure_stage_status_mapping() {
        // 检测无框 → Unrecognized(Detection)
        let r = Recognition {
            status: RecognitionStatus::Unrecognized,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Detection,
            recognized_at: String::new(),
            subjects: vec![],
        };
        assert_eq!(r.status, RecognitionStatus::Unrecognized);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Detection);

        // 分类异常 → NeedsReview(Classification)
        let r = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Classification,
            recognized_at: String::new(),
            subjects: vec![],
        };
        assert_eq!(r.status, RecognitionStatus::NeedsReview);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Classification);

        // 映射失败 → NeedsReview(Mapping)
        let r = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Mapping,
            recognized_at: String::new(),
            subjects: vec![],
        };
        assert_eq!(r.status, RecognitionStatus::NeedsReview);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Mapping);

        // 资源不可用 → NeedsReview(Assets)
        let r = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Assets,
            recognized_at: String::new(),
            subjects: vec![],
        };
        assert_eq!(r.status, RecognitionStatus::NeedsReview);
        assert_eq!(r.failure_stage, RecognitionFailureStage::Assets);

        // 全部成功 → Confirmed(None)
        let r = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(photo_domain::TaxonMatch {
                taxon_id: Some(1),
                cn_name: "乌鸫".into(),
                latin_name: "Turdus merula".into(),
                cn_level: photo_domain::CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(100),
            confidence: Some(95.5),
            bbox: Some(BBox::new(0.1, 0.2, 0.5, 0.6)),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-07-28T12:00:00+00:00".into(),
            subjects: vec![],
        };
        assert_eq!(r.status, RecognitionStatus::Confirmed);
        assert_eq!(r.failure_stage, RecognitionFailureStage::None);
        assert!(r.taxon.is_some());
    }

    /// 输入源解析：标准 JPEG 直接解码路径
    #[test]
    fn test_resolve_source_jpeg() {
        // 创建临时 JPEG 文件
        let dir = tempfile::TempDir::new().unwrap();
        let img_path = dir.path().join("test.jpg");
        let img = image::RgbImage::from_pixel(100, 100, image::Rgb([128, 64, 32]));
        img.save(&img_path).unwrap();

        let capture = Capture {
            base_name: "test".into(),
            primary_index: 0,
            source_files: vec![SourceFile {
                path: img_path,
                format: ImageFormat::Jpeg,
                file_size: None,
            }],
        };

        let result = super::pipeline::resolve_input(RecognizeInput::Capture(&capture));
        assert!(result.is_ok(), "JPEG 应直接解码成功");
    }

    /// 输入源解析：CachedBytes 有效字节优先，损坏字节回退源文件，Decoded 零解码透传
    #[test]
    fn test_resolve_input_cached_bytes_and_decoded() {
        let dir = tempfile::TempDir::new().unwrap();
        let img_path = dir.path().join("fallback.jpg");
        let img = image::RgbImage::from_pixel(64, 48, image::Rgb([10, 20, 30]));
        img.save(&img_path).unwrap();
        let valid_bytes = std::fs::read(&img_path).unwrap();

        let capture = Capture {
            base_name: "fallback".into(),
            primary_index: 0,
            source_files: vec![SourceFile {
                path: img_path,
                format: ImageFormat::Jpeg,
                file_size: None,
            }],
        };

        // 有效缓存字节：即使不走磁盘也应成功
        let decoded_bytes = super::pipeline::resolve_input(RecognizeInput::CachedBytes {
            capture: &capture,
            bytes: &valid_bytes,
        })
        .expect("有效缓存字节应解码成功");
        assert_eq!((decoded_bytes.width(), decoded_bytes.height()), (64, 48));

        // 损坏缓存字节：自动回退源文件解码成功
        let fallback_img = super::pipeline::resolve_input(RecognizeInput::CachedBytes {
            capture: &capture,
            bytes: b"corrupted",
        })
        .expect("损坏缓存字节应安全回退源文件");
        assert_eq!((fallback_img.width(), fallback_img.height()), (64, 48));

        // Decoded 直接透传
        let pre = image::DynamicImage::ImageRgb8(image::RgbImage::new(32, 24));
        let passthrough = super::pipeline::resolve_input(RecognizeInput::Decoded {
            base_name: "pre",
            image: pre,
        })
        .expect("Decoded 应直接透传");
        assert_eq!((passthrough.width(), passthrough.height()), (32, 24));
    }

    /// CPU intra_threads 在 [2, 8] 合理范围内
    #[test]
    fn test_cpu_intra_threads_in_bounds() {
        let threads = cpu_intra_threads();
        assert!((2..=8).contains(&threads), "intra_threads={threads} 越界");
    }

    /// 输入源解析：不存在的文件 → Assets 失败
    #[test]
    fn test_resolve_source_nonexistent() {
        let capture = Capture {
            base_name: "missing".into(),
            primary_index: 0,
            source_files: vec![SourceFile {
                path: PathBuf::from("/nonexistent/photo.jpg"),
                format: ImageFormat::Jpeg,
                file_size: None,
            }],
        };

        let result = super::pipeline::resolve_input(RecognizeInput::Capture(&capture));
        assert!(result.is_err());
        let (stage, _msg) = result.err().unwrap();
        assert_eq!(stage, RecognitionFailureStage::Assets);
    }

    /// 输入源解析：无法解码的文件 → Assets 失败
    #[test]
    fn test_resolve_source_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let bad_path = dir.path().join("bad.jpg");
        // 写入非图片数据
        std::fs::write(&bad_path, b"not an image").unwrap();

        let capture = Capture {
            base_name: "bad".into(),
            primary_index: 0,
            source_files: vec![SourceFile {
                path: bad_path,
                format: ImageFormat::Jpeg,
                file_size: None,
            }],
        };

        let result = super::pipeline::resolve_input(RecognizeInput::Capture(&capture));
        assert!(result.is_err());
        let (stage, _msg) = result.err().unwrap();
        assert_eq!(stage, RecognitionFailureStage::Assets);
    }

    /// 纯单元测试：各 RecognizeError 变体可创建
    #[test]
    fn test_recognize_error_variants() {
        let _ = RecognizeError::ModelLoad("test".into());
        let _ = RecognizeError::ClassificationOutputEmpty;
        let _ = RecognizeError::RawPreview("test".into());
    }

    /// 检测模型缺失时应报 ModelLoad 错误（模型目录里什么都没有）
    #[test]
    fn test_detector_model_missing_returns_modelload_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let models_dir = dir.path().join("models");
        std::fs::create_dir(&models_dir).unwrap();

        // 空模型目录：第一道检查就是 org_det.onnx
        let db_path = dir.path().join("bird_catalog.db");
        let result = Recognizer::new(&models_dir, &db_path);

        match result {
            Err(RecognizeError::ModelLoad(msg)) => {
                assert!(
                    msg.contains("org_det.onnx"),
                    "错误消息应提及 org_det.onnx, got: {msg}"
                );
            }
            Err(e) => panic!("期望 ModelLoad 错误，但得到: {e:?}"),
            Ok(_) => panic!("应返回错误但成功创建了 Recognizer"),
        }
    }

    /// 资产缺失时报可读的 ModelLoad（而不是 panic 或静默空标签）
    #[test]
    fn test_bioclip_assets_missing_dir_reports_modelload() {
        let dir = tempfile::TempDir::new().unwrap();
        match BioClipAssets::load(dir.path()) {
            Err(RecognizeError::ModelLoad(msg)) => {
                assert!(msg.contains("BioCLIP 资产缺失"), "错误消息应指明资产缺失, got: {msg}");
            }
            Err(other) => panic!("期望 ModelLoad 错误，实际其它错误: {other}"),
            Ok(_) => panic!("空目录不该加载成功"),
        }
    }

    /// #[ignore] 真实 BioCLIP 资产 + 模型端到端冒烟（手动触发）。
    ///
    /// 需要仓库根有 models/bioclip2_model_int8.onnx 与 data/taxon/（名录子集包），
    /// 缺任一个就跳过；跑法：cargo test -- --ignored -p photo-recognize -- real_bioclip
    #[test]
    #[ignore]
    fn test_real_bioclip_end_to_end_smoke() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
        let models_dir = workspace_root.join("models");
        let catalog_db = workspace_root.join("data").join("bird_catalog.db");
        let taxon_dir = workspace_root.join("data").join("taxon");
        if !models_dir.join(BIOCLIP_MODEL_FILE).exists()
            || !taxon_dir.join("txt_emb_bioclip-2.npy").exists()
        {
            eprintln!("SKIP: 缺少 BioCLIP 资产（models/bioclip2_model_int8.onnx 或 data/taxon/）");
            return;
        }

        // 资产本身：标签数与列数必须一致（不一致说明 npy/json 配错对）
        let assets = BioClipAssets::load(&taxon_dir).unwrap();
        assert!(assets.label_count() > 70_000, "中国包应有 9 万+ 类，实际 {}", assets.label_count());
        assert!(assets.label_count() < 851_968, "不该是全量包（全量与子集用同一套代码）");

        // 端到端：识别一个自建图（内容无意义，只验证链路不 panic 且给出物种结论 + 地区热切换）
        let mut recognizer = Recognizer::new(&models_dir, &catalog_db).unwrap();
        assert_eq!(recognizer.classifier_backend(), "bioclip");
        assert_eq!(
            recognizer.bird_detector_active(),
            models_dir.join(BIRD_MODEL_FILE).exists(),
            "bird_det.onnx 存在时专职鸟类检测器应处于激活状态"
        );
        assert_eq!(
            recognizer.bird_classifier_active(),
            models_dir.join(BIRDTRACE_MODEL_FILE).exists()
                && taxon_dir.join(BIRDTRACE_MAP_FILE).exists(),
            "birdtrace.onnx 与 birdtrace_map.json 均存在时专职鸟类分类器应处于激活状态"
        );
        assert!(recognizer.asset_version().is_some(), "VERSION 应被读到");
        assert!(!recognizer.region_filter_active());

        // 原地热切换地区（<1ms），不重建识别器
        let t_sw = std::time::Instant::now();
        let active = recognizer.set_region("浙江省");
        let sw_elapsed = t_sw.elapsed();
        eprintln!("set_region(浙江省) active={active} elapsed={sw_elapsed:?}");
        assert!(active, "有 bird_regions.json 时浙江省应激活地区过滤");
        assert!(recognizer.region_filter_active());
        assert!(!recognizer.set_region(""), "空串应切回全国关闭过滤");
        assert!(!recognizer.region_filter_active());

        let dir = tempfile::TempDir::new().unwrap();
        let img_path = dir.path().join("smoke.jpg");
        let img = image::RgbImage::from_fn(640, 480, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&img_path).unwrap();
        let capture = Capture {
            base_name: "bioclip_smoke".into(),
            primary_index: 0,
            source_files: vec![SourceFile {
                path: img_path,
                format: ImageFormat::Jpeg,
                file_size: None,
            }],
        };
        let rec = recognizer.recognize(&capture, None, None);
        match rec {
            Ok(r) => {
                eprintln!(
                    "BioCLIP 冒烟: status={:?} taxon={:?} conf={:?}",
                    r.status,
                    r.taxon.as_ref().map(|t| t.latin_name.clone()),
                    r.confidence
                );
                // 标签空间就是物种清单，所以有结论是必然的；无结论说明检索/映射断了
                let t = r.taxon.expect("BioCLIP 后端应给出物种结论");
                assert!(!t.latin_name.is_empty());
                assert!(!t.ranks.is_empty(), "七级分类应来自标签路径");
            }
            Err(e) => panic!("BioCLIP 端到端应返回 Ok（业务失败体现在 status）: {e}"),
        }
    }

}
