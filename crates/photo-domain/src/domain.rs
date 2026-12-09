use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 图片格式枚举
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageFormat {
    Jpeg,
    Png,
    Tiff,
    Heif,
    WebP,
    Bmp,
    Gif,
    Raw(String), // RAW 扩展名（如 "NEF"、"CR2"）
    Other,       // 除图片外的其他可查看格式（视频等）——网格统一显示徽标，不生成缩略图
}

impl std::fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Jpeg => write!(f, "JPEG"),
            Self::Png => write!(f, "PNG"),
            Self::Tiff => write!(f, "TIFF"),
            Self::Heif => write!(f, "HEIF"),
            Self::WebP => write!(f, "WebP"),
            Self::Bmp => write!(f, "BMP"),
            Self::Gif => write!(f, "GIF"),
            Self::Raw(r) => write!(f, "{}", r),
            Self::Other => write!(f, "OTHER"),
        }
    }
}

impl ImageFormat {
    /// 从文件扩展名推断格式
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_lowercase().as_str() {
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            "tif" | "tiff" => Some(Self::Tiff),
            "heif" | "heic" => Some(Self::Heif),
            "webp" => Some(Self::WebP),
            "bmp" => Some(Self::Bmp),
            "gif" => Some(Self::Gif),
            "mp4" | "mov" | "m4v" | "avi" => Some(Self::Other),
            raw if Self::is_raw_extension(raw) => Some(Self::Raw(raw.to_uppercase())),
            _ => None,
        }
    }

    /// 是否为非图片格式（视频等，网格统一徽标、不生成缩略图）
    pub fn is_other(&self) -> bool {
        matches!(self, Self::Other)
    }

    /// 判断是否是可查看文件格式（图片 + RAW + 视频）
    pub fn is_viewable(ext: &str) -> bool {
        Self::from_extension(ext).is_some()
    }

    /// RAW 扩展名白名单
    pub fn is_raw_extension(ext: &str) -> bool {
        matches!(
            ext.to_lowercase().as_str(),
            "nef"
                | "nrw"
                | "cr2"
                | "cr3"
                | "arw"
                | "srf"
                | "sr2"
                | "dng"
                | "orf"
                | "raf"
                | "pef"
                | "rw2"
                | "raw"
                | "3fr"
                | "ari"
                | "bay"
                | "cap"
                | "dcr"
                | "drf"
                | "eip"
                | "erf"
                | "fff"
                | "iiq"
                | "k25"
                | "kdc"
                | "mdc"
                | "mef"
                | "mos"
                | "mrw"
                | "ndf"
                | "obm"
                | "ori"
                | "ptx"
                | "pxn"
                | "r3d"
                | "rwl"
                | "rwz"
                | "srw"
                | "x3f"
        )
    }
}

/// 组成一次拍摄的单个源文件
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFile {
    pub path: PathBuf,
    pub format: ImageFormat,
    pub file_size: Option<u64>,
}

/// 一次快门产生的拍摄
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capture {
    pub base_name: String,
    pub source_files: Vec<SourceFile>,
    pub primary_index: usize,
}

/// 识别候选摘要（UI 展示与校核台改判列表用，与 `TaxonCandidate` 对应）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonCandidateSummary {
    /// 候选展示名（有物种名用 `TaxonMatch::display_name()`，未映射用「类别 #N」）
    pub display_name: String,
    /// 候选学名（双行展示/名录对照用；未映射时为空串）
    #[serde(default)]
    pub latin_name: String,
    /// 候选相似度（余弦相似度 × 100，0–100）
    pub confidence: Option<f32>,
}

impl TaxonCandidateSummary {
    /// 从完整候选构造轻量摘要（与 `CaptureMeta::enrich_with_recognition` 统一口径）。
    pub fn from_candidate(c: &TaxonCandidate) -> Self {
        let display_name = c
            .taxon
            .as_ref()
            .map(|t| t.display_name())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("类别 #{}", c.class_index));
        let latin_name = c
            .taxon
            .as_ref()
            .map(|t| t.latin_name.clone())
            .unwrap_or_default();
        Self {
            display_name,
            latin_name,
            confidence: Some(c.confidence),
        }
    }
}

/// 多主体识别摘要：一个识别主体的轻量展示与校核信息（UI 用，与 `Recognition.subjects` 对应）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectSummary {
    /// 主体序号（与 `SubjectRecognition.index` 对应，0 = 主主体）
    #[serde(default)]
    pub index: u32,
    /// 主体展示名（有中文名用中文名，否则学名；无结论为 "<未识别>"）
    pub display_name: String,
    /// 主体学名（双行展示/名录对照用；无物种结论时为空串）
    #[serde(default)]
    pub latin_name: String,
    /// 主体相似度（余弦相似度 × 100，0–100；人工手定或失败为 None）
    pub confidence: Option<f32>,
    /// 主体检测框（归一化 0–1，全框渲染与点击选中用）
    #[serde(default = "BBox::full")]
    pub bbox: BBox,
    /// 主体结论来源（自动识别 / 框选补充 / 候选改判 / 名录手定）
    #[serde(default)]
    pub source: SubjectSource,
    /// 人工确认标记（已确认的主体不进待复核队列）
    #[serde(default)]
    pub verified: bool,
    /// 失败阶段（None = 有结论）
    #[serde(default)]
    pub failure: RecognitionFailureStage,
    /// Top-1 与 Top-2 的相似度间隔（无候选或无 Top-1 为 None）
    #[serde(default)]
    pub gap_to_runner_up: Option<f32>,
    /// 备选候选摘要（与 `SubjectRecognition.candidates` 同序，校核台 1–5 改判用）
    #[serde(default)]
    pub candidates: Vec<TaxonCandidateSummary>,
}

impl Default for SubjectSummary {
    fn default() -> Self {
        Self {
            index: 0,
            display_name: String::new(),
            latin_name: String::new(),
            confidence: None,
            bbox: BBox::full(),
            source: SubjectSource::Auto,
            verified: false,
            failure: RecognitionFailureStage::None,
            gap_to_runner_up: None,
            candidates: Vec::new(),
        }
    }
}

impl SubjectSummary {
    /// 判断该主体是否需要人工复核（§4.3 分诊规则）：
    /// - 已人工确认（`verified == true`）→ 无需复核；
    /// - 存在失败阶段（`failure != None`）→ 需复核；
    /// - 相似度低于 `confidence_threshold` → 需复核；
    /// - `gap_threshold > 0` 且 Top-1/Top-2 间隔低于 `gap_threshold` → 需复核。
    pub fn needs_review(&self, confidence_threshold: f32, gap_threshold: f32) -> bool {
        subject_needs_review(
            self.verified,
            self.failure,
            self.confidence,
            self.gap_to_runner_up,
            confidence_threshold,
            gap_threshold,
        )
    }
}

/// 主体复核判定纯逻辑（`SubjectSummary` 与 `SubjectRecognition` 共用，单一真源）。
fn subject_needs_review(
    verified: bool,
    failure: RecognitionFailureStage,
    confidence: Option<f32>,
    gap: Option<f32>,
    confidence_threshold: f32,
    gap_threshold: f32,
) -> bool {
    if verified {
        return false;
    }
    if failure != RecognitionFailureStage::None {
        return true;
    }
    if confidence.is_some_and(|c| c < confidence_threshold) {
        return true;
    }
    if gap_threshold > 0.0 && gap.is_some_and(|g| g < gap_threshold) {
        return true;
    }
    false
}

/// 发送到前端的拍摄摘要（轻量，不含完整 SourceFile）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMeta {
    pub index: usize,
    pub base_name: String,
    pub primary_path: String,
    pub primary_format: String,
    pub file_size: Option<u64>,
    pub date_taken: Option<String>,
    pub extensions: Vec<String>,
    // --- EXIF 摘要字段（可延迟填充） ---
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens: Option<String>,
    pub exposure_time: Option<String>,
    pub f_number: Option<String>,
    pub iso: Option<u32>,
    pub focal_length: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    /// GPS 纬度（十进制度；南纬为负；EXIF 无 GPS 为 None）
    pub gps_lat: Option<f64>,
    /// GPS 经度（十进制度；西经为负；EXIF 无 GPS 为 None）
    pub gps_lon: Option<f64>,
    /// 对焦点（归一化坐标；相机未记录为 None）
    pub focus_point: Option<FocusPoint>,
    // --- 评分/色标/旗标字段（从文件夹数据库 xmp_meta 表填充） ---
    pub rating: Rating,
    pub color_label: ColorLabel,
    pub flag: Option<Flag>,
    // --- 关键词标签字段（从文件夹数据库 keywords 真相表填充，空 = 无标签） ---
    pub keywords: Vec<String>,
    // --- 识别摘要字段（从文件夹数据目录的 recognition 表填充，None = 未识别） ---
    pub taxon_name: Option<String>,
    /// Top-1 相似度（余弦相似度 × 100，跨物种不可比；见 docs/open-questions.md §1）
    pub taxon_confidence: Option<f32>,
    /// Top-1 与 Top-2 的相似度间隔（相对判据，替代跨物种不可比的绝对阈值；无候选为 None）
    pub taxon_gap: Option<f32>,
    pub recognition_status: Option<RecognitionStatus>,
    pub taxon_bbox: Option<BBox>,
    /// 多主体识别摘要（与 Recognition.subjects 对应；主主体在前，旧数据退化为单主体）
    pub subjects: Vec<SubjectSummary>,
    /// 识别失败阶段（None = 没有失败 / 没有记录）。信息栏据此把失败原因说成人话
    pub failure_stage: Option<RecognitionFailureStage>,
    /// 最接近的候选（最多 3 个，与 Top-1 一起构成「相似度 + 间隔」判据的上下文）。
    /// 识别失败或需复核时信息栏展示。
    pub candidates: Vec<TaxonCandidateSummary>,
    // --- 调整标记（从 folder_db adjustments 表回填；网格/胶片条「已调整」徽标用） ---
    /// 是否存在**非中性**调整参数（显式写全零行 = 已复位，不算「已调整」）
    pub has_adjustments: bool,
    /// 是否存在非恒等裁切（与 `has_adjustments` 同步维护；网格角标与缩略图缓存用）
    #[serde(skip)]
    pub has_crop: bool,
    /// 当前裁切几何参数哈希（0 = 无裁切；供网格/胶片条 0-syscall 查裁切缩略图缓存）
    #[serde(skip)]
    pub crop_hash: u64,
}

/// 从 Capture 构造 CaptureMeta。注意 index 固定为 0（历史调用约定，
/// 预览/EXIF 缓存会按 index 错绑），新代码请改用 [`CaptureMeta::from_capture`]。
impl From<&Capture> for CaptureMeta {
    fn from(c: &Capture) -> Self {
        Self::from_capture(c, 0)
    }
}

impl CaptureMeta {
    /// 显示用文件名：base_name（无扩展名）+ 主路径的**真实**扩展名。
    /// 不要用 primary_format 拼后缀——它是规范化格式名（如 JPEG→jpeg、TIFF→tiff），
    /// 会让 .jpg 显示成 .jpeg、.tif 显示成 .tiff（“拼接”假后缀）。
    pub fn display_name(&self) -> String {
        match std::path::Path::new(&self.primary_path)
            .extension()
            .and_then(|e| e.to_str())
        {
            Some(ext) if !ext.is_empty() => format!("{}.{}", self.base_name, ext),
            _ => self.base_name.clone(),
        }
    }

    /// 源文件是不是**空的**（0 字节）。
    ///
    /// 复制/传输中断会在盘上留下 0 字节残骸：文件存在（所以扫描会列出来）但解不出任何像素，
    /// 缩略图/预览/识别全都拿不到结果，只会在日志里报「源文件为空」。UI 据此标记，
    /// 用户可筛选出来重新拷贝或删除。为什么不做成独立字段：扫描期本来就 stat 过大小，
    /// 再存一份布尔值属于冗余（scanner 已把 file_size 填进 SourceFile）。
    pub fn is_empty_source(&self) -> bool {
        self.file_size == Some(0)
    }

    /// 从 Capture 构造 CaptureMeta，显式指定 index（预览图/EXIF 回填/缩略图缓存的键）。
    /// source_files 为空或 primary_index 越界时退化到首个源文件/空主路径，绝不 panic。
    pub fn from_capture(c: &Capture, index: usize) -> Self {
        let primary = c
            .source_files
            .get(c.primary_index)
            .or_else(|| c.source_files.first());
        let ext_list: Vec<String> = c
            .source_files
            .iter()
            .map(|f| {
                f.path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_uppercase())
                    .unwrap_or_default()
            })
            .collect();
        Self {
            index,
            base_name: c.base_name.clone(),
            primary_path: primary
                .map(|f| f.path.to_string_lossy().to_string())
                .unwrap_or_default(),
            primary_format: primary.map(|f| f.format.to_string()).unwrap_or_default(),
            file_size: primary.and_then(|f| f.file_size),
            date_taken: None,
            extensions: ext_list,
            camera_make: None,
            camera_model: None,
            lens: None,
            exposure_time: None,
            f_number: None,
            iso: None,
            focal_length: None,
            image_width: None,
            image_height: None,
            gps_lat: None,
            gps_lon: None,
            focus_point: None,
            rating: Rating::None,
            color_label: ColorLabel::None,
            flag: None,
            keywords: Vec::new(),
            taxon_name: None,
            taxon_confidence: None,
            taxon_gap: None,
            recognition_status: None,
            taxon_bbox: None,
            subjects: Vec::new(),
            failure_stage: None,
            candidates: Vec::new(),
            has_adjustments: false,
            has_crop: false,
            crop_hash: 0,
        }
    }

    /// 填充 EXIF 摘要字段（由调用方负责提取 ExifMetadata，本方法只做字段拷贝）
    pub fn enrich_with_exif(&mut self, exif: &ExifMetadata) {
        self.camera_make = exif.camera.make.clone();
        self.camera_model = exif.camera.model.clone();
        self.lens = exif.camera.lens.clone();
        self.exposure_time = exif.shooting.exposure_time.clone();
        self.f_number = exif.shooting.f_number.clone();
        self.iso = exif.shooting.iso;
        self.focal_length = exif.shooting.focal_length.clone();
        self.image_width = exif.image_width;
        self.image_height = exif.image_height;
        self.date_taken = exif.date_time_original.clone();
        self.focus_point = exif.focus_point;
        // GPS：EXIF 存 DMS 元组（南纬/西经符号已由提取层施加在度分量上），
        // 此处统一转十进制度供前端展示/地图链接
        self.gps_lat = exif.gps.latitude.map(|(d, m, s)| dms_to_decimal(d, m, s));
        self.gps_lon = exif.gps.longitude.map(|(d, m, s)| dms_to_decimal(d, m, s));
        // 如果 EXIF 没有文件大小，回退到 fs::metadata
        if self.file_size.is_none() {
            self.file_size = std::fs::metadata(std::path::Path::new(&self.primary_path))
                .ok()
                .map(|m| m.len());
        }
    }

    /// 填充评分/颜色标签/旗标（由调用方负责从文件夹数据库读取 XmpMetadata）
    pub fn enrich_with_xmp(&mut self, xmp: &XmpMetadata) {
        self.rating = xmp.rating();
        self.color_label = xmp.color_label();
        self.flag = xmp.flag();
    }

    /// 填充关键词标签（由调用方负责从文件夹数据库 keywords 真相表读取）
    pub fn enrich_with_keywords(&mut self, keywords: &[String]) {
        self.keywords = keywords.to_vec();
    }

    /// 填充识别摘要字段（由调用方负责从文件夹数据目录读取 Recognition）。
    ///
    /// 单一真源口径：
    /// - 顶层物种优先取 `recognition.taxon`，若为 None 则回退到首个无失败且有结论的
    ///   主体（旧数据或框选追加场景下避免顶层为空导致 UI 显示「无记录」）；
    /// - 展示名统一用 `TaxonMatch::display_name()`（无中文名回落学名，空串归一为 None）；
    /// - 回退到主体时，`taxon_confidence` 与 `taxon_gap` 同步取该回退主体的值。
    pub fn enrich_with_recognition(&mut self, recognition: &Recognition) {
        let fallback_subject = if recognition.taxon.is_none() {
            recognition
                .subjects
                .iter()
                .find(|s| s.failure == RecognitionFailureStage::None && s.taxon.is_some())
        } else {
            None
        };
        let primary_taxon = recognition
            .taxon
            .as_ref()
            .or_else(|| fallback_subject.and_then(|s| s.taxon.as_ref()));
        self.taxon_name = primary_taxon
            .map(|t| t.display_name())
            .filter(|name| !name.is_empty());
        let (confidence, candidates_for_gap) = match fallback_subject {
            Some(subj) => (subj.confidence, subj.candidates.as_slice()),
            None => (recognition.confidence, recognition.candidates.as_slice()),
        };
        self.taxon_confidence = confidence;
        self.taxon_gap = gap_to_runner_up(confidence, candidates_for_gap);
        self.recognition_status = Some(recognition.status);
        self.taxon_bbox = recognition.bbox;
        // 失败原因与最接近候选：信息栏要显示「失败阶段中文 + 候选」，不接线的话这两项
        // 在手册 §9.7 里写了很久但从没出现在界面上（docs/todo.md #13.5）
        self.failure_stage = Some(recognition.failure_stage);
        self.candidates = recognition
            .candidates
            .iter()
            .take(3)
            .map(TaxonCandidateSummary::from_candidate)
            .collect();
        // 多主体：有 subjects 用 subjects；旧数据（空）以顶层字段退化为单主体
        self.subjects = if recognition.subjects.is_empty() {
            recognition
                .taxon
                .as_ref()
                .map(|t| {
                    let display = t.display_name();
                    vec![SubjectSummary {
                        index: 0,
                        display_name: if display.is_empty() {
                            "<未识别>".to_string()
                        } else {
                            display
                        },
                        latin_name: t.latin_name.clone(),
                        confidence: recognition.confidence,
                        bbox: recognition.bbox.unwrap_or_else(BBox::full),
                        source: SubjectSource::Auto,
                        verified: false,
                        failure: recognition.failure_stage,
                        gap_to_runner_up: gap_to_runner_up(
                            recognition.confidence,
                            &recognition.candidates,
                        ),
                        candidates: recognition
                            .candidates
                            .iter()
                            .map(TaxonCandidateSummary::from_candidate)
                            .collect(),
                    }]
                })
                .unwrap_or_default()
        } else {
            recognition
                .subjects
                .iter()
                .map(|s| SubjectSummary {
                    index: s.index,
                    display_name: s
                        .taxon
                        .as_ref()
                        .map(|t| t.display_name())
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "<未识别>".to_string()),
                    latin_name: s
                        .taxon
                        .as_ref()
                        .map(|t| t.latin_name.clone())
                        .unwrap_or_default(),
                    confidence: s.confidence,
                    bbox: s.bbox,
                    source: s.source,
                    verified: s.verified,
                    failure: s.failure,
                    gap_to_runner_up: gap_to_runner_up(s.confidence, &s.candidates),
                    candidates: s
                        .candidates
                        .iter()
                        .map(TaxonCandidateSummary::from_candidate)
                        .collect(),
                })
                .collect()
        };
    }

    /// 统计本张照片中需要复核的主体数量（§6.2 状态栏汇总用）。
    pub fn needs_review_count(&self, confidence_threshold: f32, gap_threshold: f32) -> usize {
        self.subjects
            .iter()
            .filter(|s| s.needs_review(confidence_threshold, gap_threshold))
            .count()
    }

    /// 本张照片是否应进入「待复核主体」队列（§6.2）：
    /// - 有主体列表时：任一主体满足 `SubjectSummary::needs_review`；
    /// - 无主体列表时（旧数据失败行）：`recognition_status == Some(NeedsReview)`。
    pub fn has_subject_needing_review(
        &self,
        confidence_threshold: f32,
        gap_threshold: f32,
    ) -> bool {
        if !self.subjects.is_empty() {
            self.subjects
                .iter()
                .any(|s| s.needs_review(confidence_threshold, gap_threshold))
        } else {
            self.recognition_status == Some(RecognitionStatus::NeedsReview)
        }
    }

    /// 本张照片未确认主体中的最低相似度（复核队列按「最可疑先看」升序排序用）。
    /// 若存在未确认且无相似度的失败主体返回 `Some(-1.0)` 排在最前；全已确认或无主体返回 `None`。
    pub fn min_unverified_confidence(&self) -> Option<f32> {
        let mut min: Option<f32> = None;
        for s in &self.subjects {
            if s.verified {
                continue;
            }
            let val = if s.failure != RecognitionFailureStage::None {
                -1.0
            } else if let Some(c) = s.confidence {
                c
            } else {
                continue;
            };
            min = Some(match min {
                Some(cur) => cur.min(val),
                None => val,
            });
        }
        min
    }
}

/// 评分
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rating {
    None = 0,
    One = 1,
    Two = 2,
    Three = 3,
    Four = 4,
    Five = 5,
}

/// 颜色标签
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorLabel {
    None,
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

/// Pick/Reject 旗标
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Flag {
    Pick,
    Reject,
}

/// 筛选条件
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterCriteria {
    /// 按文件类型过滤
    pub format_filter: Option<ImageFormat>,
    /// 按物种中文名过滤（多选，空 = 不过滤）
    #[serde(default)]
    pub taxon_names: Vec<String>,
    /// 按日期范围过滤
    pub date_from: Option<chrono::NaiveDate>,
    pub date_to: Option<chrono::NaiveDate>,
    /// 按评分过滤
    pub min_rating: Option<Rating>,
    /// 按颜色标签过滤
    pub color_label: Option<ColorLabel>,
    /// 按旗标过滤（Pick/Reject/None）
    pub flag_filter: Option<Flag>,
    /// 如果为 true，只显示没有标记旗标的照片
    pub unflagged_filter: bool,
    /// 按识别状态过滤（含"未识别"= 无识别记录）
    #[serde(default)]
    pub recognition_filter: RecognitionFilter,
}

impl FilterCriteria {
    /// 是否有激活的筛选条件（任一字段非默认）。
    /// 无筛选时操作集 = 全部文件，批量文件操作应拒绝执行（防误操作）。
    pub fn has_active_filter(&self) -> bool {
        self.format_filter.is_some()
            || !self.taxon_names.is_empty()
            || self.date_from.is_some()
            || self.date_to.is_some()
            || self.min_rating.is_some()
            || self.color_label.is_some()
            || self.flag_filter.is_some()
            || self.unflagged_filter
            || self.recognition_filter != RecognitionFilter::All
    }
}

/// 排序方式
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortBy {
    FileName,
    DateTaken,
    FileSize,
    Rating,
    Modified,
    /// 按全张未确认主体最低相似度升序（复核队列最可疑先看）
    LowestConfidence,
}

impl SortBy {
    /// 机器可读稳定标识（下拉/配置/日志共用）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FileName => "file_name",
            Self::DateTaken => "date_taken",
            Self::FileSize => "file_size",
            Self::Rating => "rating",
            Self::Modified => "modified",
            Self::LowestConfidence => "lowest_confidence",
        }
    }

    /// 从稳定标识解析排序方式
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "file_name" => Some(Self::FileName),
            "date_taken" => Some(Self::DateTaken),
            "file_size" => Some(Self::FileSize),
            "rating" => Some(Self::Rating),
            "modified" => Some(Self::Modified),
            "lowest_confidence" => Some(Self::LowestConfidence),
            _ => None,
        }
    }
}


/// 排序方向
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// 批量文件操作类型（作用于当前筛选结果，ADR 0006）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchOpType {
    /// 复制到目标目录
    Copy,
    /// 删除（回收站）
    Delete,
    /// 移动到目标目录
    Move,
}

impl BatchOpType {
    /// 是否需要目标目录（删除操作不需要）
    pub fn needs_target_dir(&self) -> bool {
        !matches!(self, Self::Delete)
    }

    /// 执行的动作标签
    pub fn action_label(&self) -> &'static str {
        match self {
            Self::Copy => "复制",
            Self::Delete => "删除",
            Self::Move => "移动",
        }
    }
}

impl std::fmt::Display for BatchOpType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.action_label())
    }
}

// ============================================================================
// Exif 数据类型（纯结构体，提取/读写机械在 photo-engine 中）
// ============================================================================

/// 相机制造商信息
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraInfo {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
}

/// 拍摄参数
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShootingParams {
    pub exposure_time: Option<String>,
    pub f_number: Option<String>,
    pub iso: Option<u32>,
    pub focal_length: Option<String>,
    pub exposure_compensation: Option<String>,
    pub white_balance: Option<String>,
}

/// GPS 信息
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpsInfo {
    pub latitude: Option<(f64, f64, f64)>,
    pub longitude: Option<(f64, f64, f64)>,
    pub altitude: Option<f64>,
}

/// 度分秒 → 十进制度。
/// 南纬/西经的负号约定由 EXIF 提取层施加在度分量上（deg 为负）；分/秒恒为正，
/// 因此符号施加在整体结果上：-116°23'29" → -(116 + 23/60 + 29/3600) ≈ -116.3914
/// （直接 deg + min/60 + sec/3600 会把 -116°23' 算成 -115.6°，西半球严重偏移）。
pub fn dms_to_decimal(deg: f64, min: f64, sec: f64) -> f64 {
    let magnitude = deg.abs() + min / 60.0 + sec / 3600.0;
    // 用 is_sign_negative 而非 deg < 0.0：0°xx′S/W 的度分量是 -0.0，
    // 比较运算会把它当成非负而翻到另一个半球
    if deg.is_sign_negative() {
        -magnitude
    } else {
        magnitude
    }
}

/// 对焦点形状（EXIF SubjectArea 三形态 / RAW makernotes 映射）
/// 纯枚举不加 rename（对齐 Rating/ColorLabel 约定）：变体按原名序列化。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum FocusShape {
    /// 仅中心点（SubjectArea 1 值 / Fuji FocusPixel / Nikon·Panasonic AFPointSelected）
    Point,
    /// 圆形区域（SubjectArea 2 值：圆心 + 直径）
    Circle,
    /// 矩形区域（SubjectArea 3 值：左上角 + 宽高）
    Rectangle,
}

/// 对焦点：归一化坐标（0–1，相对 orientation 修正后的显示方向），形状决定渲染形态。
///
/// 字段语义随形状变化：`Point` 时 (x, y) 为点位置、width/height 为 0；`Circle` 时
/// (x, y) 为圆心、width = height = 直径；`Rectangle` 时 (x, y) 为左上角、width/height 为宽高。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusPoint {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub shape: FocusShape,
}

impl FocusPoint {
    /// 构造点形状焦点并夹紧到 0–1
    pub fn point(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            width: 0.0,
            height: 0.0,
            shape: FocusShape::Point,
        }
    }

    /// 构造圆形区域焦点（width/height 为直径）并夹紧到 0–1
    pub fn circle(x: f32, y: f32, d: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            width: d.clamp(0.0, 1.0),
            height: d.clamp(0.0, 1.0),
            shape: FocusShape::Circle,
        }
    }

    /// 构造矩形区域焦点（(x, y) 为左上角）并夹紧到 0–1
    pub fn rectangle(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            width: w.clamp(0.0, 1.0),
            height: h.clamp(0.0, 1.0),
            shape: FocusShape::Rectangle,
        }
    }
}

/// 完整的 EXIF 元数据
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExifMetadata {
    pub camera: CameraInfo,
    pub shooting: ShootingParams,
    pub gps: GpsInfo,
    pub date_time_original: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub file_size: Option<u64>,
    pub color_space: Option<String>,
    pub orientation: Option<u16>,
    /// 对焦点（EXIF SubjectArea / RAW makernotes；相机未记录为 None）
    pub focus_point: Option<FocusPoint>,
}

// ============================================================================
// 识别数据类型（纯结构体，推理机械在 photo-recognize 中，持久化机械在 photo-engine 中）
// ============================================================================

/// 检测框：归一化坐标 [x1, y1, x2, y2]（0–1，相对图像宽高）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl BBox {
    /// 构造并夹紧到 0–1 范围
    pub fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        // NaN/Inf 归零：f32::clamp 对 NaN 返回 NaN，会一路流进推理与持久化
        let clamp01 = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        Self {
            x1: clamp01(x1),
            y1: clamp01(y1),
            x2: clamp01(x2),
            y2: clamp01(y2),
        }
    }

    /// 解析数据库文本格式 "x1,y1,x2,y2"
    pub fn parse(s: &str) -> Option<Self> {
        // 严格四段：filter_map 会把畸形串（多段/含垃圾段）悄悄拼成 4 个值；
        // NaN/Inf 也必须拒绝（clamp 对 NaN 返回 NaN，会污染推理与持久化）
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() != 4 {
            return None;
        }
        let mut v = [0.0f32; 4];
        for (i, p) in parts.iter().enumerate() {
            let x: f32 = p.trim().parse().ok()?;
            if !x.is_finite() {
                return None;
            }
            v[i] = x;
        }
        Some(Self::new(v[0], v[1], v[2], v[3]))
    }

    /// 序列化为数据库文本格式 "x1,y1,x2,y2"
    pub fn to_db_string(&self) -> String {
        format!("{},{},{},{}", self.x1, self.y1, self.x2, self.y2)
    }

    /// 整图归一化框 `[0, 0, 1, 1]`
    pub fn full() -> Self {
        Self {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0,
        }
    }

    /// 归一化面积（退化框返回 0.0）
    pub fn area(&self) -> f32 {
        (self.x2 - self.x1).max(0.0) * (self.y2 - self.y1).max(0.0)
    }

    /// 两框交并比 IoU（0.0–1.0；并集面积 ≤ 0 时返回 0.0）
    pub fn iou(&self, other: &BBox) -> f32 {
        let ix1 = self.x1.max(other.x1);
        let iy1 = self.y1.max(other.y1);
        let ix2 = self.x2.min(other.x2);
        let iy2 = self.y2.min(other.y2);
        let inter = (ix2 - ix1).max(0.0) * (iy2 - iy1).max(0.0);
        let union = self.area() + other.area() - inter;
        if union <= 0.0 { 0.0 } else { inter / union }
    }
}

/// 非破坏性裁切与拉直参数（对标 Lightroom Crop & Straighten，per-capture）。
///
/// 坐标定义在「已应用离散朝向（`quarter_turns` / `flip_h` / `flip_v`）与细粒度拉直旋转（`angle`）」
/// 后的归一化拉直画幅 `[0, 1] × [0, 1]` 内，严格满足无黑边约束（四角始终位于原图有效像素内）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropParams {
    /// 左边界（0.0–1.0）
    #[serde(default)]
    pub left: f32,
    /// 上边界（0.0–1.0）
    #[serde(default)]
    pub top: f32,
    /// 右边界（0.0–1.0）
    #[serde(default = "default_crop_one")]
    pub right: f32,
    /// 下边界（0.0–1.0）
    #[serde(default = "default_crop_one")]
    pub bottom: f32,
    /// 细粒度旋转/拉直角度（度，范围 `-45.0..=45.0`，正值 = 图像顺时针旋转）
    #[serde(default)]
    pub angle: f32,
    /// 90° 顺时针旋转增量次数（`0..=3`）
    #[serde(default)]
    pub quarter_turns: u8,
    /// 水平镜像翻转
    #[serde(default)]
    pub flip_h: bool,
    /// 垂直镜像翻转
    #[serde(default)]
    pub flip_v: bool,
    /// 是否锁定长宽比（LR 默认开启并锁定原图比例）
    #[serde(default = "default_true")]
    pub aspect_locked: bool,
    /// 指定宽/高比例：`None` + `aspect_locked=true` 表示原图比例；`Some(r)` 为目标比例
    #[serde(default)]
    pub aspect_ratio: Option<f32>,
}

fn default_crop_one() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

impl Default for CropParams {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
            angle: 0.0,
            quarter_turns: 0,
            flip_h: false,
            flip_v: false,
            aspect_locked: true,
            aspect_ratio: None,
        }
    }
}

impl CropParams {
    /// 是否为恒等裁切（全图、0° 拉直、无 90° 旋转、无翻转）
    pub fn is_identity(&self) -> bool {
        self.left.abs() < 1e-4
            && self.top.abs() < 1e-4
            && (self.right - 1.0).abs() < 1e-4
            && (self.bottom - 1.0).abs() < 1e-4
            && self.angle.abs() < 1e-3
            && (self.quarter_turns % 4) == 0
            && !self.flip_h
            && !self.flip_v
    }

    /// 过滤 NaN/Inf、钳制角度/朝向并保证裁切矩形至少有 1% 宽高。
    pub fn sanitized(&self) -> Self {
        let mut angle = if self.angle.is_finite() {
            self.angle.clamp(-45.0, 45.0)
        } else {
            0.0
        };
        if angle.abs() < 1e-4 {
            angle = 0.0;
        }
        // 非 0° 旋转时，位于旋转后突出角区域的合法裁切框在拉直坐标系中允许略超出 [0, 1]，
        // 具体无黑边边界由 `photo_engine::crop::constrain_crop_to_image` 按旋转 OBB 解析约束。
        let (lo, hi) = if angle == 0.0 {
            (0.0_f32, 1.0_f32)
        } else {
            (-2.0_f32, 3.0_f32)
        };
        const MIN_SPAN: f32 = 0.01;
        let clamp_span = |a: f32, b: f32, da: f32, db: f32| -> (f32, f32) {
            let mut x1 = if a.is_finite() { a.clamp(lo, hi) } else { da };
            let mut x2 = if b.is_finite() { b.clamp(lo, hi) } else { db };
            if x1 > x2 {
                std::mem::swap(&mut x1, &mut x2);
            }
            if x2 - x1 < MIN_SPAN {
                let mid = ((x1 + x2) * 0.5).clamp(lo + MIN_SPAN * 0.5, hi - MIN_SPAN * 0.5);
                x1 = (mid - MIN_SPAN * 0.5).max(lo);
                x2 = (x1 + MIN_SPAN).min(hi);
                x1 = (x2 - MIN_SPAN).max(lo);
            }
            (x1, x2)
        };
        let (left, right) = clamp_span(self.left, self.right, 0.0, 1.0);
        let (top, bottom) = clamp_span(self.top, self.bottom, 0.0, 1.0);
        let aspect_ratio = self
            .aspect_ratio
            .filter(|r| r.is_finite() && *r > 0.01 && *r < 100.0);
        Self {
            left,
            top,
            right,
            bottom,
            angle,
            quarter_turns: self.quarter_turns % 4,
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            aspect_locked: self.aspect_locked,
            aspect_ratio,
        }
    }

    /// 应用 90° 旋转次数后的离散画幅像素尺寸。
    pub fn oriented_dimensions(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let w = src_w.max(1);
        let h = src_h.max(1);
        if (self.quarter_turns % 2) == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// 裁切后的最终输出像素尺寸（至少 1×1）。
    pub fn output_dimensions(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let s = self.sanitized();
        let (ow, oh) = s.oriented_dimensions(src_w, src_h);
        if s.is_identity() {
            return (ow, oh);
        }
        let w = ((s.right - s.left) as f64 * ow as f64).round().max(1.0) as u32;
        let h = ((s.bottom - s.top) as f64 * oh as f64).round().max(1.0) as u32;
        (w, h)
    }

    /// 裁切几何参数哈希（用于缩略图缓存键；忽略锁定/预设标志以免切锁失效缓存）。
    /// 恒等裁切固定返回 0。
    pub fn cache_hash(&self) -> u64 {
        let s = self.sanitized();
        if s.is_identity() {
            return 0;
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |bytes: &[u8]| {
            for &b in bytes {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        mix(&((s.left * 10_000.0).round() as i32).to_le_bytes());
        mix(&((s.top * 10_000.0).round() as i32).to_le_bytes());
        mix(&((s.right * 10_000.0).round() as i32).to_le_bytes());
        mix(&((s.bottom * 10_000.0).round() as i32).to_le_bytes());
        mix(&((s.angle * 100.0).round() as i32).to_le_bytes());
        mix(&[s.quarter_turns % 4, u8::from(s.flip_h), u8::from(s.flip_v)]);
        if h == 0 { 1 } else { h }
    }
}

/// 调整参数（参数化非破坏，ADR 0007）：per-capture，全零 = 无调整（短路现有渲染路径）。
/// 含曝光/对比度/饱和度/阴影/高光/色温/色调（像素色调）+ 非破坏裁切与拉直（几何）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdjustParams {
    /// 曝光（EV，±3.0，步进 0.3；+1.0 EV = 曝光量翻倍）
    pub exposure: f32,
    /// 对比度（-100 ~ +100，0 中性）
    pub contrast: i32,
    /// 饱和度（-100 ~ +100，0 中性；-100 = 去饱和）
    pub saturation: i32,
    /// 阴影（-100 ~ +100，0 中性；正 = 提亮暗部，负 = 压暗暗部）
    pub shadows: i32,
    /// 高光（-100 ~ +100，0 中性；正 = 提亮亮部，负 = 回收亮部）
    pub highlights: i32,
    /// 色温（-100 ~ +100，0 中性；正 = 暖（抬 R 压 B），负 = 冷）
    pub temperature: i32,
    /// 色调（-100 ~ +100，0 中性；正 = 品红（抬 R/B 压 G），负 = 绿）
    pub tint: i32,
    /// 非破坏裁切与拉直（默认全图 0°）
    #[serde(default)]
    pub crop: CropParams,
}

impl Default for AdjustParams {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 0,
            saturation: 0,
            shadows: 0,
            highlights: 0,
            temperature: 0,
            tint: 0,
            crop: CropParams::default(),
        }
    }
}

impl AdjustParams {
    /// 色调 7 项是否全部中性（不含裁切）
    pub fn is_tone_neutral(&self) -> bool {
        self.exposure == 0.0
            && self.contrast == 0
            && self.saturation == 0
            && self.shadows == 0
            && self.highlights == 0
            && self.temperature == 0
            && self.tint == 0
    }

    /// 是否为无调整（色调全零 且 裁切为恒等）——渲染路径短路到现有 8-bit 链路
    pub fn is_neutral(&self) -> bool {
        self.is_tone_neutral() && self.crop.is_identity()
    }

    /// 保留自身裁切，套用另一份参数的 7 项色调（Ctrl+Shift+V / 预设复用口径）
    pub fn with_tone_from(&self, other: &Self) -> Self {
        Self {
            exposure: other.exposure,
            contrast: other.contrast,
            saturation: other.saturation,
            shadows: other.shadows,
            highlights: other.highlights,
            temperature: other.temperature,
            tint: other.tint,
            crop: self.crop,
        }
    }

    /// 保留自身 7 项色调，替换裁切参数（独立复制/粘贴裁切口径）
    pub fn with_crop(&self, crop: CropParams) -> Self {
        Self { crop, ..*self }
    }
}

/// 识别状态（三态；无识别记录 = 未识别，不占枚举值）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecognitionStatus {
    /// 检测、分类、名录映射全部成功
    Confirmed,
    /// 管线中途失败（分类异常 / 名录映射失败 / 源图不可用），需人工复核
    NeedsReview,
    /// 检测阶段未发现鸟
    Unrecognized,
}

impl RecognitionStatus {
    /// 数据库存储文本
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NeedsReview => "needs_review",
            Self::Unrecognized => "unrecognized",
        }
    }

    /// 从数据库文本解析
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "confirmed" => Some(Self::Confirmed),
            "needs_review" => Some(Self::NeedsReview),
            "unrecognized" => Some(Self::Unrecognized),
            _ => None,
        }
    }
}

/// 识别失败阶段
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecognitionFailureStage {
    #[default]
    None,
    Detection,
    Classification,
    Mapping,
    Assets,
}

impl RecognitionFailureStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Detection => "detection",
            Self::Classification => "classification",
            Self::Mapping => "mapping",
            Self::Assets => "assets",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "detection" => Some(Self::Detection),
            "classification" => Some(Self::Classification),
            "mapping" => Some(Self::Mapping),
            "assets" => Some(Self::Assets),
            _ => None,
        }
    }

    /// 面向用户的失败原因说明
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::None => "",
            Self::Detection => "检测异常",
            Self::Classification => "分类异常",
            Self::Mapping => "名录映射失败",
            Self::Assets => "源图不可用",
        }
    }
}

/// 物种匹配：识别器给出的一个物种结论（见 docs/adr/0008）。
///
/// BioCLIP 直接以标签的学名为答案（名录里查得到才有 taxon_id）。所以
/// **模型的结论不依赖本地名录是否有这个物种** —— 名录只提供中文名与主键。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonMatch {
    /// 名录库 animal_info 主键（名录里没有这个物种时为 None）
    pub taxon_id: Option<i64>,
    /// 中文名（空串 = 三个中文名源都没收这个名字）
    pub cn_name: String,
    /// 学名（拉丁名，双名）
    pub latin_name: String,
    /// 中文名来自哪一级（种 / 属 / 科 / 无）
    pub cn_level: CnLevel,
    /// 七级分类 [界, 门, 纲, 目, 科, 属, 种]，空串 = 该级缺
    pub ranks: Vec<String>,
}

impl TaxonMatch {
    /// 展示名（见 docs/open-questions.md §5）：
    /// - 种级中文名 → 直接用
    /// - 只有属/科级中文名（种级缺失）→ 「属中文名 + 学名」（`粉褶蕈属 Entoloma` 式），
    ///   单看属名会被当成种名
    /// - 三级中文名都没有（全量标签空间 26%）→ 只能显示学名
    pub fn display_name(&self) -> String {
        if self.cn_name.is_empty() {
            self.latin_name.clone()
        } else if self.cn_level == CnLevel::Species {
            self.cn_name.clone()
        } else {
            format!("{} {}", self.cn_name, self.latin_name)
        }
    }
}

/// 中文名的级别：识别器给的是学名，中文名按 种 → 属 → 科 三级回落
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CnLevel {
    /// 种级中文名
    Species,
    /// 回落到属级中文名
    Genus,
    /// 回落到科级中文名
    Family,
    /// 三级都没有（只能显示学名）
    Missing,
}

impl CnLevel {
    /// 数据库存储文本
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Species => "species",
            Self::Genus => "genus",
            Self::Family => "family",
            Self::Missing => "missing",
        }
    }

    /// 从数据库文本解析
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "species" => Some(Self::Species),
            "genus" => Some(Self::Genus),
            "family" => Some(Self::Family),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// Top-N 候选（含未映射项：taxon 为 None 表示该候选没落到任何物种上）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonCandidate {
    /// 识别器原始类别号（BioCLIP 标签下标）
    pub class_index: u32,
    /// 相似度（余弦相似度 × 100，跨物种不可比）
    pub confidence: f32,
    /// 该候选对应的物种（未命中为 None）
    pub taxon: Option<TaxonMatch>,
}

/// Top-1 与 Top-2 的相似度间隔（相对判据）；没有候选（分类失败）时为 None。
///
/// `candidates` 不含 Top-1 自身（见 `Classifier::classify`），所以首位就是第二名。
/// 绝对相似度跨物种不可比（实测没有干净阈值），间隔是替代判据——见 docs/open-questions.md §1。
pub fn gap_to_runner_up(top1: Option<f32>, candidates: &[TaxonCandidate]) -> Option<f32> {
    let top1 = top1?;
    let runner_up = candidates.first()?.confidence;
    Some(top1 - runner_up)
}

/// 一次识别的完整结果（不含路径；路径是持久化层的键）
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recognition {
    pub status: RecognitionStatus,
    /// Top-1 物种匹配（未检出 / 分类失败时为 None）
    pub taxon: Option<TaxonMatch>,
    /// Top-1 原始类别号（诊断用）
    pub class_index: Option<u32>,
    /// Top-1 相似度（余弦相似度 × 100，0–100；跨物种不可比，见 docs/open-questions.md §1）
    pub confidence: Option<f32>,
    /// 检测框（检测失败为 None）
    pub bbox: Option<BBox>,
    /// Top-5 候选（含 Top-1 自身除外的备选；分类失败为空）
    pub candidates: Vec<TaxonCandidate>,
    pub failure_stage: RecognitionFailureStage,
    /// ISO8601 时间戳
    pub recognized_at: String,
    /// 多主体：每个检测到的主体的识别结论（主主体在 0 位）。
    /// 单主体 = 1 个元素；顶层 taxon/confidence/bbox/candidates 恒 = 主主体（subjects[0]），
    /// 兼容既有展示；旧数据（无 subjects 列）subjects 为空，读侧以顶层字段兜底。
    pub subjects: Vec<SubjectRecognition>,
}

/// 主体结论来源（§5.1）：用于区分自动识别与人工结论，供重认保护（§5.2）使用。
/// 纯枚举不加 rename（对齐 `RecognitionStatus` / `Rating` 约定）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubjectSource {
    /// 管线自动识别（默认；旧 JSON 缺键读回即此值）
    #[default]
    Auto,
    /// 手动框选补充（`Recognition::append_subject` 写入）
    ManualRegion,
    /// 校核台从 Top-5 候选改判
    Picked,
    /// 名录搜索手动指定
    Manual,
}

/// 一张照片里的一个识别主体（多主体数组元素）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectRecognition {
    /// 主体序号（检测顺序；0 = 主主体）
    pub index: u32,
    /// 主体检测框（归一化 0-1，相对原图）
    pub bbox: BBox,
    /// 该主体的物种结论
    pub taxon: Option<TaxonMatch>,
    /// 该主体 Top-1 原始类别号（诊断用）
    pub class_index: Option<u32>,
    /// 该主体 Top-1 相似度（余弦相似度 × 100，0–100）
    pub confidence: Option<f32>,
    /// 该主体 Top-5 候选
    pub candidates: Vec<TaxonCandidate>,
    /// 该主体失败阶段（None = 有结论）
    pub failure: RecognitionFailureStage,
    /// 主体结论来源（旧数据缺键回退 `Auto`）
    #[serde(default)]
    pub source: SubjectSource,
    /// 人工确认标记（旧数据缺键回退 `false`；确认/改判/手定后置 `true`）
    #[serde(default)]
    pub verified: bool,
}

impl SubjectRecognition {
    /// 是否属于受重认保护的人工主体（非自动来源或已人工确认，见 §5.2）。
    pub fn is_human_protected(&self) -> bool {
        self.source != SubjectSource::Auto || self.verified
    }

    /// 判断该主体是否需要人工复核（与 `SubjectSummary::needs_review` 同源）。
    pub fn needs_review(&self, confidence_threshold: f32, gap_threshold: f32) -> bool {
        let gap = gap_to_runner_up(self.confidence, &self.candidates);
        subject_needs_review(
            self.verified,
            self.failure,
            self.confidence,
            gap,
            confidence_threshold,
            gap_threshold,
        )
    }
}

/// 重认保护合并的 IoU 命中阈值（§5.2）：新自动框与保留人工框 IoU ≥ 0.5 时丢弃新框。
pub const MERGE_IOU_THRESHOLD: f32 = 0.5;

/// 重认保护合并（§5.2 硬保证）：重跑自动识别时绝不冲掉人工结论。
///
/// 规则：
/// 1. 保留旧记录中 `source != SubjectSource::Auto || verified` 的全部人工主体；
/// 2. 新识别的 `Auto` 主体与任意保留人工主体 IoU ≥ 0.5 时丢弃（人工结论优先）；其余新主体并入；
/// 3. 重新连续编号 `index = 0..`，顶层字段从 `subjects[0]` 同步回填，刷新 `recognized_at`，
///    重新聚合 `RecognitionStatus`（无任何主体时保留 `new` 的状态与失败阶段，避免覆盖 `Assets` 等失败）。
pub fn merge_recognition(old: Option<&Recognition>, mut new: Recognition) -> Recognition {
    let mut merged: Vec<SubjectRecognition> = old
        .map(|o| {
            o.subjects
                .iter()
                .filter(|s| s.is_human_protected())
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let preserved_count = merged.len();
    for subj in new.subjects.drain(..) {
        let overlapped_manual = subj.source == SubjectSource::Auto
            && merged[..preserved_count]
                .iter()
                .any(|kept| kept.bbox.iou(&subj.bbox) >= MERGE_IOU_THRESHOLD);
        if !overlapped_manual {
            merged.push(subj);
        }
    }

    for (i, subj) in merged.iter_mut().enumerate() {
        subj.index = i as u32;
    }

    if merged.is_empty() {
        // 无任何保留或新增主体：保留 new 的原始状态/失败阶段（如 Assets / Detection）
        new.recognized_at = chrono::Utc::now().to_rfc3339();
        return new;
    }

    new.subjects = merged;
    new.sync_top_level_and_status();
    new.recognized_at = chrono::Utc::now().to_rfc3339();
    new
}

impl Recognition {
    /// 旧数据兜底：当 `subjects` 为空但顶层字段有内容时，先物化为 `subjects[0]`，
    /// 避免在旧记录上追加或校核时丢失既有顶层结论。
    fn ensure_subjects_materialized(&mut self) {
        if self.subjects.is_empty()
            && (self.taxon.is_some() || !self.candidates.is_empty() || self.bbox.is_some())
        {
            self.subjects.push(SubjectRecognition {
                index: 0,
                bbox: self.bbox.unwrap_or_else(BBox::full),
                taxon: self.taxon.clone(),
                class_index: self.class_index,
                confidence: self.confidence,
                candidates: self.candidates.clone(),
                failure: self.failure_stage,
                source: SubjectSource::Auto,
                verified: false,
            });
        }
    }

    /// 顶层字段与整张状态单一真源同步：
    /// - 顶层字段恒 = `subjects[0]`（若 `subjects` 为空则全部清空）；
    /// - 任一主体 `failure == None` → `Confirmed(None)`；
    /// - 全失败 → `NeedsReview(首个失败阶段)`；
    /// - 无主体 → `Unrecognized(Detection)`。
    fn sync_top_level_and_status(&mut self) {
        if let Some(primary) = self.subjects.first().cloned() {
            self.taxon = primary.taxon;
            self.class_index = primary.class_index;
            self.confidence = primary.confidence;
            self.bbox = Some(primary.bbox);
            self.candidates = primary.candidates;
            if self
                .subjects
                .iter()
                .any(|s| s.failure == RecognitionFailureStage::None)
            {
                self.status = RecognitionStatus::Confirmed;
                self.failure_stage = RecognitionFailureStage::None;
            } else {
                self.status = RecognitionStatus::NeedsReview;
                self.failure_stage = self
                    .subjects
                    .iter()
                    .find(|s| s.failure != RecognitionFailureStage::None)
                    .map(|s| s.failure)
                    .unwrap_or(RecognitionFailureStage::Detection);
            }
        } else {
            self.taxon = None;
            self.class_index = None;
            self.confidence = None;
            self.bbox = None;
            self.candidates.clear();
            self.status = RecognitionStatus::Unrecognized;
            self.failure_stage = RecognitionFailureStage::Detection;
        }
    }

    /// 手动框选补充主体：把框选识别出的新主体追加进 subjects（漏检补充语义），
    /// 自动标为 `SubjectSource::ManualRegion`。
    ///
    /// - 旧数据（subjects 空）先把顶层字段物化为「主主体」subject 0，再追加——
    ///   这样旧的识别结论不被覆盖，手动框选的成为补充主体
    /// - 新主体 index = 现有最大 index + 1；顶层字段保持 = 主主体（subjects[0]）
    /// - 状态重新聚合：任一主体有结论（failure == None）→ Confirmed；全失败 → NeedsReview
    /// - recognized_at 刷新为当前时间
    pub fn append_subject(mut self, mut subject: SubjectRecognition) -> Recognition {
        self.ensure_subjects_materialized();
        let next_index = self
            .subjects
            .iter()
            .map(|s| s.index)
            .max()
            .map(|m| m + 1)
            .unwrap_or(0);
        subject.index = next_index;
        subject.source = SubjectSource::ManualRegion;
        self.subjects.push(subject);
        self.sync_top_level_and_status();
        self.recognized_at = chrono::Utc::now().to_rfc3339();
        self
    }

    /// 校核改判：把 `subject_index` 对应主体切换为 `candidates[candidate_idx]`，
    /// 置 `source = Picked`、`verified = true`、同步顶层与状态。
    /// 原 Top-1 若有物种结论与相似度会换回候选列表并按相似度降序排列，便于误点后切回。
    /// 若主体不存在、候选越界或候选未映射到物种（`taxon == None`），返回 `false` 不做修改。
    pub fn pick_subject_candidate(&mut self, subject_index: u32, candidate_idx: usize) -> bool {
        self.ensure_subjects_materialized();
        let Some(subj) = self.subjects.iter_mut().find(|s| s.index == subject_index) else {
            return false;
        };
        if subj
            .candidates
            .get(candidate_idx)
            .and_then(|c| c.taxon.as_ref())
            .is_none()
        {
            return false;
        }
        let picked = subj.candidates.remove(candidate_idx);
        if let (Some(old_taxon), Some(old_cls), Some(old_conf)) =
            (subj.taxon.take(), subj.class_index, subj.confidence)
        {
            subj.candidates.push(TaxonCandidate {
                class_index: old_cls,
                confidence: old_conf,
                taxon: Some(old_taxon),
            });
            subj.candidates.sort_by(|a, b| {
                b.confidence
                    .partial_cmp(&a.confidence)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        subj.taxon = picked.taxon;
        subj.class_index = Some(picked.class_index);
        subj.confidence = Some(picked.confidence);
        subj.failure = RecognitionFailureStage::None;
        subj.source = SubjectSource::Picked;
        subj.verified = true;
        self.sync_top_level_and_status();
        self.recognized_at = chrono::Utc::now().to_rfc3339();
        true
    }

    /// 校核手定物种：为 `subject_index` 指定名录物种，置 `source = Manual`、`verified = true`、
    /// 清空 `confidence`/`class_index`/`candidates`、`failure = None`，同步顶层与状态。
    /// 主体不存在时返回 `false`。
    pub fn set_subject_manual_taxon(&mut self, subject_index: u32, taxon: TaxonMatch) -> bool {
        self.ensure_subjects_materialized();
        let Some(subj) = self.subjects.iter_mut().find(|s| s.index == subject_index) else {
            return false;
        };
        subj.taxon = Some(taxon);
        subj.class_index = None;
        subj.confidence = None;
        subj.candidates.clear();
        subj.failure = RecognitionFailureStage::None;
        subj.source = SubjectSource::Manual;
        subj.verified = true;
        self.sync_top_level_and_status();
        self.recognized_at = chrono::Utc::now().to_rfc3339();
        true
    }

    /// 校核确认/取消确认：更新 `subject_index` 的 `verified` 标记。主体不存在时返回 `false`。
    pub fn set_subject_verified(&mut self, subject_index: u32, verified: bool) -> bool {
        self.ensure_subjects_materialized();
        let Some(subj) = self.subjects.iter_mut().find(|s| s.index == subject_index) else {
            return false;
        };
        subj.verified = verified;
        self.sync_top_level_and_status();
        true
    }

    /// 校核删除误检主体：移除 `subject_index`，连续重排剩余主体 `index = 0..`，
    /// 重算顶层字段与照片状态（删空时回落为 `Unrecognized(Detection)`）。主体不存在返回 `false`。
    pub fn remove_subject(&mut self, subject_index: u32) -> bool {
        self.ensure_subjects_materialized();
        let Some(pos) = self.subjects.iter().position(|s| s.index == subject_index) else {
            return false;
        };
        self.subjects.remove(pos);
        for (i, subj) in self.subjects.iter_mut().enumerate() {
            subj.index = i as u32;
        }
        self.sync_top_level_and_status();
        self.recognized_at = chrono::Utc::now().to_rfc3339();
        true
    }
}

/// 识别状态筛选条件
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecognitionFilter {
    /// 全部（不筛选）
    #[default]
    All,
    Confirmed,
    NeedsReview,
    /// 含待复核主体（任一未确认主体低于相似度/间隔阈值或失败）
    NeedsReviewSubject,
    Unrecognized,
    /// 未识别（无识别记录）
    NotRecognized,
}

impl RecognitionFilter {
    /// 机器可读稳定标识
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Confirmed => "confirmed",
            Self::NeedsReview => "needs_review",
            Self::NeedsReviewSubject => "needs_review_subject",
            Self::Unrecognized => "unrecognized",
            Self::NotRecognized => "not_recognized",
        }
    }

    /// 从稳定标识解析筛选条件
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "all" => Some(Self::All),
            "confirmed" => Some(Self::Confirmed),
            "needs_review" => Some(Self::NeedsReview),
            "needs_review_subject" => Some(Self::NeedsReviewSubject),
            "unrecognized" => Some(Self::Unrecognized),
            "not_recognized" => Some(Self::NotRecognized),
            _ => None,
        }
    }

    /// 面向界面的中文名（筛选栏与折叠摘要共用）
    pub fn label(&self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Confirmed => "已识别",
            Self::NeedsReview => "待人工确认",
            Self::NeedsReviewSubject => "待复核主体",
            Self::Unrecognized => "未识别",
            Self::NotRecognized => "尚未识别",
        }
    }
}

// ============================================================================
// XMP 数据类型（纯结构体 + 枚举转换，读写机械在 photo-engine 中）
// ============================================================================

/// XMP 中存储的 PT 元数据
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XmpMetadata {
    /// 评分 (0-5)
    pub rating: u8,
    /// 颜色标签 (空字符串表示无)
    pub color_label: String,
    /// 旗标: "" | "pick" | "reject"
    pub flag: String,
}

impl XmpMetadata {
    pub fn rating(&self) -> Rating {
        match self.rating {
            1 => Rating::One,
            2 => Rating::Two,
            3 => Rating::Three,
            4 => Rating::Four,
            5 => Rating::Five,
            _ => Rating::None,
        }
    }

    pub fn set_rating(&mut self, rating: Rating) {
        self.rating = rating as u8;
    }

    pub fn color_label(&self) -> ColorLabel {
        match self.color_label.as_str() {
            "red" => ColorLabel::Red,
            "yellow" => ColorLabel::Yellow,
            "green" => ColorLabel::Green,
            "blue" => ColorLabel::Blue,
            "purple" => ColorLabel::Purple,
            _ => ColorLabel::None,
        }
    }

    pub fn set_color_label(&mut self, label: ColorLabel) {
        self.color_label = match label {
            ColorLabel::Red => "red".into(),
            ColorLabel::Yellow => "yellow".into(),
            ColorLabel::Green => "green".into(),
            ColorLabel::Blue => "blue".into(),
            ColorLabel::Purple => "purple".into(),
            ColorLabel::None => "".into(),
        };
    }

    pub fn flag(&self) -> Option<Flag> {
        match self.flag.as_str() {
            "pick" => Some(Flag::Pick),
            "reject" => Some(Flag::Reject),
            _ => None,
        }
    }

    pub fn set_flag(&mut self, flag: Option<Flag>) {
        self.flag = match flag {
            Some(Flag::Pick) => "pick".into(),
            Some(Flag::Reject) => "reject".into(),
            None => "".into(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_from_jpg() {
        assert_eq!(ImageFormat::from_extension("jpg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_extension("JPEG"), Some(ImageFormat::Jpeg));
    }

    #[test]
    fn test_format_from_raw() {
        assert_eq!(
            ImageFormat::from_extension("NEF"),
            Some(ImageFormat::Raw("NEF".to_string()))
        );
    }

    #[test]
    fn test_raw_extension_whitelist() {
        assert!(ImageFormat::is_raw_extension("NEF"));
        assert!(ImageFormat::is_raw_extension("cr2"));
        assert!(ImageFormat::is_raw_extension("DNG"));
        assert!(!ImageFormat::is_raw_extension("jpg"));
        assert!(!ImageFormat::is_raw_extension("mp4"));
    }


    #[test]
    fn test_format_from_png() {
        assert_eq!(ImageFormat::from_extension("png"), Some(ImageFormat::Png));
    }

    #[test]
    fn test_format_from_tiff() {
        assert_eq!(ImageFormat::from_extension("tif"), Some(ImageFormat::Tiff));
        assert_eq!(ImageFormat::from_extension("TIFF"), Some(ImageFormat::Tiff));
    }

    #[test]
    fn test_format_gif() {
        assert_eq!(ImageFormat::from_extension("gif"), Some(ImageFormat::Gif));
    }

    #[test]
    fn test_invalid_extension() {
        assert_eq!(ImageFormat::from_extension("txt"), None);
        assert_eq!(ImageFormat::from_extension("exe"), None);
    }

    #[test]
    fn test_video_extension() {
        assert_eq!(ImageFormat::from_extension("mp4"), Some(ImageFormat::Other));
        assert_eq!(ImageFormat::from_extension("MOV"), Some(ImageFormat::Other));
        assert!(ImageFormat::Other.is_other());
        assert!(!ImageFormat::Jpeg.is_other());
    }

    #[test]
    fn test_is_viewable() {
        assert!(ImageFormat::is_viewable("jpg"));
        assert!(ImageFormat::is_viewable("nef"));
        assert!(ImageFormat::is_viewable("mp4"), "视频也应可查看（显示徽标）");
        assert!(!ImageFormat::is_viewable("txt"));
    }

    #[test]
    fn test_is_empty_source_only_for_zero_bytes() {
        let mut meta = CaptureMeta::from_capture(
            &Capture {
                base_name: "a".into(),
                source_files: vec![SourceFile {
                    path: std::path::PathBuf::from("/tmp/a.jpg"),
                    format: ImageFormat::Jpeg,
                    file_size: Some(0),
                }],
                primary_index: 0,
            },
            0,
        );
        assert!(meta.is_empty_source(), "0 字节 = 空源文件");
        meta.file_size = Some(1024);
        assert!(!meta.is_empty_source(), "有内容就不算空");
        meta.file_size = None;
        assert!(!meta.is_empty_source(), "大小未知不能冤判成空（可能只是 stat 失败）");
    }

    #[test]
    fn test_enrich_with_xmp_fills_fields() {
        let mut xmp = XmpMetadata::default();
        xmp.set_rating(Rating::Three);
        xmp.set_color_label(ColorLabel::Green);
        xmp.set_flag(Some(Flag::Pick));

        let mut cm = CaptureMeta {
            index: 0,
            base_name: "IMG_0001".into(),
            primary_path: "/tmp/IMG_0001.jpg".into(),
            primary_format: "JPEG".into(),
            file_size: None,
            date_taken: None,
            extensions: vec![],
            camera_make: None,
            camera_model: None,
            lens: None,
            exposure_time: None,
            f_number: None,
            iso: None,
            focal_length: None,
            image_width: None,
            image_height: None,
            gps_lat: None,
            gps_lon: None,
            focus_point: None,
            rating: Rating::None,
            color_label: ColorLabel::None,
            flag: None,
            keywords: Vec::new(),
            taxon_name: None,
            taxon_confidence: None,
            taxon_gap: None,
            recognition_status: None,
            taxon_bbox: None,
            subjects: vec![],
            failure_stage: None,
            candidates: Vec::new(),
            has_adjustments: false,
            has_crop: false,
            crop_hash: 0,
        };
        cm.enrich_with_xmp(&xmp);
        assert_eq!(cm.rating, Rating::Three);
        assert_eq!(cm.color_label, ColorLabel::Green);
        assert_eq!(cm.flag, Some(Flag::Pick));
    }

    #[test]
    fn test_xmp_metadata_default() {
        let m = XmpMetadata::default();
        assert_eq!(m.rating, 0);
        assert_eq!(m.color_label, "");
        assert_eq!(m.flag, "");
    }

    #[test]
    fn test_xmp_rating_conversion() {
        let mut m = XmpMetadata::default();
        m.set_rating(Rating::Four);
        assert_eq!(m.rating, 4);
        assert_eq!(m.rating(), Rating::Four);
    }

    #[test]
    fn test_xmp_color_label_conversion() {
        let mut m = XmpMetadata::default();
        m.set_color_label(ColorLabel::Red);
        assert_eq!(m.color_label, "red");
        assert_eq!(m.color_label(), ColorLabel::Red);
    }

    #[test]
    fn test_xmp_flag_conversion() {
        let mut m = XmpMetadata::default();
        m.set_flag(Some(Flag::Pick));
        assert_eq!(m.flag, "pick");
        assert_eq!(m.flag(), Some(Flag::Pick));

        m.set_flag(None);
        assert_eq!(m.flag, "");
        assert_eq!(m.flag(), None);
    }

    #[test]
    fn test_exif_default_metadata_is_empty() {
        let meta = ExifMetadata::default();
        assert!(meta.camera.make.is_none());
        assert!(meta.camera.model.is_none());
        assert!(meta.shooting.iso.is_none());
        assert!(meta.image_width.is_none());
        assert!(meta.image_height.is_none());
        assert!(meta.file_size.is_none());
        assert!(meta.focus_point.is_none());
    }

    #[test]
    fn test_focus_point_constructors_clamp_and_shape() {
        // 点：width/height 为 0，坐标夹紧
        let p = FocusPoint::point(1.5, -0.2);
        assert_eq!(p.shape, FocusShape::Point);
        assert_eq!(p.x, 1.0);
        assert_eq!(p.y, 0.0);
        assert_eq!(p.width, 0.0);
        assert_eq!(p.height, 0.0);
        // 圆：width = height = 直径
        let c = FocusPoint::circle(0.3, 0.4, 0.2);
        assert_eq!(c.shape, FocusShape::Circle);
        assert_eq!(c.width, 0.2);
        assert_eq!(c.height, 0.2);
        // 矩形：左上角 + 宽高
        let r = FocusPoint::rectangle(0.1, 0.1, 0.5, 0.3);
        assert_eq!(r.shape, FocusShape::Rectangle);
        assert_eq!(r.x, 0.1);
        assert_eq!(r.width, 0.5);
        assert_eq!(r.height, 0.3);
    }

    #[test]
    fn test_focus_point_serde_roundtrip_camel_case() {
        let r = FocusPoint::rectangle(0.1, 0.2, 0.5, 0.3);
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"shape\":\"Rectangle\""), "got: {json}");
        let back: FocusPoint = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn test_enrich_with_exif_copies_focus_point() {
        let mk = || CaptureMeta::from_capture(
            &Capture {
                base_name: "G".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        let mut exif = ExifMetadata::default();
        exif.image_width = Some(4000);
        exif.image_height = Some(3000);
        exif.focus_point = Some(FocusPoint::point(0.5, 0.5));
        let mut cm = mk();
        cm.enrich_with_exif(&exif);
        assert_eq!(cm.focus_point, exif.focus_point);
        // 无焦点记录时保持 None
        exif.focus_point = None;
        let mut cm2 = mk();
        cm2.enrich_with_exif(&exif);
        assert!(cm2.focus_point.is_none());
    }

    #[test]
    fn test_dms_to_decimal_conversion() {
        // 东经 116°23'45" ≈ 116.39583；南纬/西经负号由提取层施加在度分量上
        let d = dms_to_decimal(116.0, 23.0, 45.0);
        assert!((d - 116.39583).abs() < 1e-4, "实际 {d}");
        // 符号只来自度分量（模拟 S/W 已施加负号）
        let s = dms_to_decimal(-30.0, 30.0, 0.0);
        assert!((s - (-30.5)).abs() < 1e-9);
        // 整度/整分边界
        assert_eq!(dms_to_decimal(10.0, 0.0, 0.0), 10.0);
        assert!((dms_to_decimal(0.0, 30.0, 0.0) - 0.5).abs() < 1e-9);
        // -0.0（0°xx′S/W）必须判负：deg < 0.0 会漏判
        assert!(dms_to_decimal(-0.0, 30.0, 0.0) < 0.0);
    }

    #[test]
    fn test_enrich_with_exif_fills_gps_decimal() {
        let mut exif = ExifMetadata::default();
        // 北纬 39°54'26"、西经 116°23'29"（西经符号在度分量上，模拟 exif.rs 施加）
        exif.gps.latitude = Some((39.0, 54.0, 26.0));
        exif.gps.longitude = Some((-116.0, 23.0, 29.0));
        let mut cm = CaptureMeta::from_capture(
            &Capture {
                base_name: "G".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        assert!(cm.gps_lat.is_none(), "默认无 GPS");
        cm.enrich_with_exif(&exif);
        let lat = cm.gps_lat.expect("回填后应有纬度");
        let lon = cm.gps_lon.expect("回填后应有经度");
        assert!((lat - (39.0 + 54.0 / 60.0 + 26.0 / 3600.0)).abs() < 1e-9);
        assert!(lon < 0.0, "西经应为负: {lon}");
        assert!((lon - (-(116.0 + 23.0 / 60.0 + 29.0 / 3600.0))).abs() < 1e-9);
    }

    #[test]
    fn test_bbox_db_string_roundtrip() {
        let b = BBox::new(0.1, 0.2, 0.8, 0.9);
        let parsed = BBox::parse(&b.to_db_string()).unwrap();
        assert_eq!(parsed, b);
    }

    #[test]
    fn test_bbox_new_clamps_to_unit_range() {
        let b = BBox::new(-0.5, 0.2, 1.3, 0.9);
        assert_eq!(b, BBox { x1: 0.0, y1: 0.2, x2: 1.0, y2: 0.9 });
    }

    #[test]
    fn test_bbox_parse_rejects_malformed() {
        assert!(BBox::parse("0.1,0.2,0.3").is_none());
        assert!(BBox::parse("not,a,box,here").is_none());
        assert!(BBox::parse("").is_none());
        // 多段/垃圾段不能被 filter_map 悄悄拼成合法四值
        assert!(BBox::parse("0.1,0.2,0.3,0.4,garbage").is_none());
        // NaN 必须拒绝（clamp 对 NaN 返回 NaN，会污染推理与持久化）
        assert!(BBox::parse("0.1,0.2,0.3,NaN").is_none());
        assert!(BBox::new(f32::NAN, 0.2, 0.3, 0.4).x1 == 0.0);
    }

    #[test]
    fn test_recognition_status_str_roundtrip() {
        for s in [
            RecognitionStatus::Confirmed,
            RecognitionStatus::NeedsReview,
            RecognitionStatus::Unrecognized,
        ] {
            assert_eq!(RecognitionStatus::from_str(s.as_str()), Some(s));
        }
        assert_eq!(RecognitionStatus::from_str("pending"), None);
    }

    // ── 手动框选补充：Recognition::append_subject ──

    fn subject(index: u32, latin: &str, cn: &str, failure: RecognitionFailureStage) -> SubjectRecognition {
        SubjectRecognition {
            index,
            bbox: BBox::new(0.1, 0.1, 0.4, 0.4),
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: cn.to_string(),
                latin_name: latin.to_string(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(index),
            confidence: Some(80.0),
            candidates: vec![],
            failure,
            source: SubjectSource::Auto,
            verified: false,
        }
    }

    fn base_rec() -> Recognition {
        Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: "长耳鸮".to_string(),
                latin_name: "Asio otus".to_string(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(0),
            confidence: Some(70.0),
            bbox: Some(BBox::new(0.0, 0.0, 0.5, 0.5)),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-09-22T10:00:00Z".to_string(),
            subjects: vec![subject(0, "Asio otus", "长耳鸮", RecognitionFailureStage::None)],
        }
    }

    #[test]
    fn test_append_subject_appends_with_next_index() {
        let rec = base_rec().append_subject(subject(99, "Entoloma", "粉褶蕈属", RecognitionFailureStage::None));
        assert_eq!(rec.subjects.len(), 2);
        // 新主体 index = 现有最大 + 1（忽略入参里的 99，重新编号）
        assert_eq!(rec.subjects[1].index, 1);
        assert_eq!(rec.subjects[1].taxon.as_ref().unwrap().latin_name, "Entoloma");
        // 顶层仍 = 主主体（subjects[0]），不因追加而变
        assert_eq!(rec.taxon.as_ref().unwrap().latin_name, "Asio otus");
        assert_eq!(rec.status, RecognitionStatus::Confirmed);
    }

    #[test]
    fn test_append_subject_failure_moves_status_to_needs_review() {
        // 两个主体都有结论 → 追加一个失败主体 → 整张仍 Confirmed（任一有结论）
        let rec = base_rec().append_subject(subject(1, "x", "y", RecognitionFailureStage::Classification));
        assert_eq!(rec.status, RecognitionStatus::Confirmed);
        assert_eq!(rec.subjects[1].failure, RecognitionFailureStage::Classification);
        // 全部失败 → NeedsReview（首个失败阶段）
        let all_fail = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Classification,
            recognized_at: "2026-09-22T10:00:00Z".to_string(),
            subjects: vec![subject(0, "a", "b", RecognitionFailureStage::Classification)],
        };
        let rec = all_fail.append_subject(subject(1, "c", "d", RecognitionFailureStage::Mapping));
        assert_eq!(rec.status, RecognitionStatus::NeedsReview);
        assert_eq!(rec.failure_stage, RecognitionFailureStage::Classification);
    }

    /// 回归（用户报「框选识别出来了，结果栏却显示『无记录』」）：照片此前是 Unrecognized
    /// （subjects 空、顶层无结论），框选补到一个有结论的主体 → 该主体成为 subjects[0]，
    /// **顶层字段必须跟着 subjects[0]**（文档承诺「顶层恒 = 主主体」）。不同步的话
    /// 展示层只读顶层 taxon 就会显示成「无记录」，而状态却是 Confirmed。
    #[test]
    fn test_append_subject_into_conclusionless_record_syncs_top_level() {
        let legacy = Recognition {
            status: RecognitionStatus::Unrecognized,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Detection,
            recognized_at: "2026-09-23T10:00:00Z".to_string(),
            subjects: vec![],
        };
        let rec = legacy.append_subject(subject(
            0,
            "Padda oryzivora",
            "爪哇禾雀",
            RecognitionFailureStage::None,
        ));
        // 无结论的旧记录不该凭空多出一个「空主体」
        assert_eq!(rec.subjects.len(), 1);
        assert_eq!(rec.status, RecognitionStatus::Confirmed);
        assert_eq!(
            rec.taxon.as_ref().map(|t| t.latin_name.as_str()),
            Some("Padda oryzivora"),
            "顶层必须同步为主主体（subjects[0]），否则展示层显示空"
        );
        assert_eq!(rec.confidence, Some(80.0));
        assert_eq!(rec.class_index, Some(0));
    }

    #[test]
    fn test_append_subject_legacy_empty_subjects_materializes_top_level() {
        // 旧数据：subjects 空但顶层有结论 → 先物化为 subject 0，新主体为 subject 1
        let legacy = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: "白鹭".to_string(),
                latin_name: "Egretta garzetta".to_string(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(3),
            confidence: Some(90.0),
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-08-01T10:00:00Z".to_string(),
            subjects: vec![],
        };
        let rec = legacy.append_subject(subject(0, "Entoloma", "粉褶蕈属", RecognitionFailureStage::None));
        assert_eq!(rec.subjects.len(), 2);
        assert_eq!(rec.subjects[0].taxon.as_ref().unwrap().latin_name, "Egretta garzetta");
        assert_eq!(rec.subjects[0].index, 0);
        assert_eq!(rec.subjects[1].index, 1);
        // 顶层保持 = 物化后的主主体（旧结论）
        assert_eq!(rec.taxon.as_ref().unwrap().latin_name, "Egretta garzetta");
        assert_eq!(rec.status, RecognitionStatus::Confirmed);
    }

    #[test]
    fn test_failure_stage_str_roundtrip_and_messages() {
        for s in [
            RecognitionFailureStage::None,
            RecognitionFailureStage::Detection,
            RecognitionFailureStage::Classification,
            RecognitionFailureStage::Mapping,
            RecognitionFailureStage::Assets,
        ] {
            assert_eq!(RecognitionFailureStage::from_str(s.as_str()), Some(s));
        }
        assert_eq!(RecognitionFailureStage::Mapping.user_message(), "名录映射失败");
    }

    #[test]
    fn test_display_name_uses_real_extension() {
        // .jpg 文件：规范化格式名是 JPEG，必须显示 .jpg 而非 .jpeg
        let cm = CaptureMeta::from(&Capture {
            base_name: "IMG_1234".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/IMG_1234.jpg"),
                format: ImageFormat::Jpeg,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        assert_eq!(cm.display_name(), "IMG_1234.jpg");

        // .tif 文件：必须显示 .tif 而非 .tiff
        let cm = CaptureMeta::from(&Capture {
            base_name: "SCAN_01".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/SCAN_01.tif"),
                format: ImageFormat::Tiff,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        assert_eq!(cm.display_name(), "SCAN_01.tif");

        // RAW：真实扩展名（.nef）优先
        let cm = CaptureMeta::from(&Capture {
            base_name: "DSC_0001".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/DSC_0001.nef"),
                format: ImageFormat::Raw("NEF".into()),
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        assert_eq!(cm.display_name(), "DSC_0001.nef");

        // 无扩展名：回退 base_name
        let cm = CaptureMeta::from(&Capture {
            base_name: "README".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/README"),
                format: ImageFormat::Other,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        assert_eq!(cm.display_name(), "README");
    }

    #[test]
    fn test_enrich_with_recognition_confirmed() {
        let rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: Some(42),
                cn_name: "大山雀".into(),
                latin_name: "Parus major".into(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(1066),
            confidence: Some(85.3),
            bbox: Some(BBox::new(0.1, 0.2, 0.8, 0.9)),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-07-28T12:00:00Z".into(),
            subjects: vec![],
        };
        let mut cm = CaptureMeta::from(&Capture {
            base_name: "DSC_0001".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/DSC_0001.jpg"),
                format: ImageFormat::Jpeg,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.taxon_name.as_deref(), Some("大山雀"));
        assert_eq!(cm.taxon_confidence, Some(85.3));
        assert_eq!(cm.recognition_status, Some(RecognitionStatus::Confirmed));
        assert!(cm.taxon_bbox.is_some());
        assert_eq!(cm.taxon_gap, None, "没有候选就没有间隔");
    }

    #[test]
    fn test_display_name_falls_back_by_cn_level() {
        let mk = |cn: &str, level: CnLevel| TaxonMatch {
            taxon_id: None,
            cn_name: cn.into(),
            latin_name: "Entoloma nitidum".into(),
            cn_level: level,
            ranks: vec![],
        };
        // 种级中文名：直接用
        assert_eq!(mk("大山雀", CnLevel::Species).display_name(), "大山雀");
        // 只有属/科级中文名：附上学名（单看属名会被当成种名）
        assert_eq!(
            mk("粉褶蕈属", CnLevel::Genus).display_name(),
            "粉褶蕈属 Entoloma nitidum"
        );
        assert_eq!(
            mk("膨痂锈菌科", CnLevel::Family).display_name(),
            "膨痂锈菌科 Entoloma nitidum"
        );
        // 三级中文名都没有：只能显示学名
        assert_eq!(
            mk("", CnLevel::Missing).display_name(),
            "Entoloma nitidum"
        );
    }

    #[test]
    fn test_gap_to_runner_up() {
        // candidates 不含 Top-1 自身（classifier 已 skip(1)），所以首位就是第二名
        let cands = vec![
            TaxonCandidate { class_index: 2, confidence: 60.0, taxon: None },
            TaxonCandidate { class_index: 3, confidence: 30.0, taxon: None },
        ];
        assert_eq!(gap_to_runner_up(Some(72.5), &cands), Some(12.5));
        assert_eq!(gap_to_runner_up(Some(72.5), &[]), None, "分类失败无候选 → 无间隔");
        assert_eq!(gap_to_runner_up(None, &cands), None, "无 Top-1 → 无间隔");

        // 摘要回填走同一条口径
        let mut cm = CaptureMeta::from(&Capture {
            base_name: "A".into(),
            source_files: vec![],
            primary_index: 0,
        });
        cm.enrich_with_recognition(&Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: "粉褶蕈属".into(),
                latin_name: "Entoloma nitidum".into(),
                cn_level: CnLevel::Genus,
                ranks: vec![],
            }),
            class_index: Some(1),
            confidence: Some(72.5),
            bbox: None,
            candidates: cands,
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-09-23T00:00:00Z".into(),
            subjects: vec![],
        });
        assert_eq!(cm.taxon_gap, Some(12.5));
        assert_eq!(cm.taxon_name.as_deref(), Some("粉褶蕈属 Entoloma nitidum"));
        assert_eq!(cm.subjects[0].display_name, "粉褶蕈属 Entoloma nitidum");
    }

    #[test]
    fn test_enrich_with_recognition_latin_fallback_and_empty_name_normalization() {
        let mut cm = CaptureMeta::from_capture(
            &Capture {
                base_name: "A".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        // 无中文名（BioCLIP 常见）：taxon_name 与 subjects 均回落学名
        cm.enrich_with_recognition(&Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: String::new(),
                latin_name: "Corvus corax".into(),
                cn_level: CnLevel::Missing,
                ranks: vec![],
            }),
            class_index: Some(10),
            confidence: Some(66.0),
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-01T00:00:00Z".into(),
            subjects: vec![],
        });
        assert_eq!(cm.taxon_name.as_deref(), Some("Corvus corax"));
        assert_eq!(cm.subjects.len(), 1);
        assert_eq!(cm.subjects[0].display_name, "Corvus corax");

        // 中文名与学名皆为空串：taxon_name 归一为 None，不留空白字符串
        cm.enrich_with_recognition(&Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: Some(TaxonMatch {
                taxon_id: None,
                cn_name: String::new(),
                latin_name: String::new(),
                cn_level: CnLevel::Missing,
                ranks: vec![],
            }),
            class_index: None,
            confidence: Some(50.0),
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Mapping,
            recognized_at: "2026-10-01T00:00:00Z".into(),
            subjects: vec![],
        });
        assert_eq!(cm.taxon_name, None);
    }

    #[test]
    fn test_enrich_with_recognition_falls_back_to_first_concluded_subject() {
        let mut cm = CaptureMeta::from_capture(
            &Capture {
                base_name: "B".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        // 顶层 taxon 为 None；subjects[0] 失败、subjects[1] 有结论（仅学名）
        let rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-01T00:00:00Z".into(),
            subjects: vec![
                SubjectRecognition {
                    index: 0,
                    bbox: BBox::new(0.0, 0.0, 0.3, 0.3),
                    taxon: Some(TaxonMatch {
                        taxon_id: None,
                        cn_name: "失败主体不应命中".into(),
                        latin_name: "Ignored sp.".into(),
                        cn_level: CnLevel::Species,
                        ranks: vec![],
                    }),
                    class_index: Some(1),
                    confidence: Some(40.0),
                    candidates: vec![],
                    failure: RecognitionFailureStage::Classification,
                    source: SubjectSource::Auto,
                    verified: false,
                },
                SubjectRecognition {
                    index: 1,
                    bbox: BBox::new(0.4, 0.4, 0.8, 0.8),
                    taxon: Some(TaxonMatch {
                        taxon_id: None,
                        cn_name: String::new(),
                        latin_name: "Padda oryzivora".into(),
                        cn_level: CnLevel::Missing,
                        ranks: vec![],
                    }),
                    class_index: Some(2),
                    confidence: Some(81.5),
                    candidates: vec![TaxonCandidate {
                        class_index: 3,
                        confidence: 70.0,
                        taxon: None,
                    }],
                    failure: RecognitionFailureStage::None,
                    source: SubjectSource::Auto,
                    verified: false,
                },
            ],
        };
        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.taxon_name.as_deref(), Some("Padda oryzivora"));
        assert_eq!(cm.taxon_confidence, Some(81.5));
        assert_eq!(cm.taxon_gap, Some(11.5));
        assert_eq!(cm.subjects.len(), 2);
        assert_eq!(cm.subjects[1].display_name, "Padda oryzivora");
    }

    #[test]
    fn test_subjects_serde_roundtrip() {
        let subject = SubjectRecognition {
            index: 0,
            bbox: BBox::new(0.1, 0.2, 0.4, 0.5),
            taxon: Some(TaxonMatch {
                taxon_id: Some(1),
                cn_name: "乌鸫".into(),
                latin_name: "Turdus merula".into(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(7),
            confidence: Some(88.0),
            candidates: vec![],
            failure: RecognitionFailureStage::None,
            source: SubjectSource::Picked,
            verified: true,
        };
        let json = serde_json::to_string(&subject).unwrap();
        let back: SubjectRecognition = serde_json::from_str(&json).unwrap();
        assert_eq!(back, subject);
        assert_eq!(back.source, SubjectSource::Picked);
        assert!(back.verified);
    }

    #[test]
    fn test_enrich_with_recognition_multi_subject_builds_summary() {
        let rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(TaxonMatch {
                taxon_id: Some(1),
                cn_name: "乌鸫".into(),
                latin_name: "Turdus merula".into(),
                cn_level: CnLevel::Species,
                ranks: vec![],
            }),
            class_index: Some(7),
            confidence: Some(88.0),
            bbox: Some(BBox::new(0.1, 0.2, 0.3, 0.4)),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-07-28T12:00:00Z".into(),
            subjects: vec![
                SubjectRecognition {
                    index: 0,
                    bbox: BBox::new(0.1, 0.2, 0.3, 0.4),
                    taxon: Some(TaxonMatch {
                        taxon_id: Some(1),
                        cn_name: "乌鸫".into(),
                        latin_name: "Turdus merula".into(),
                        cn_level: CnLevel::Species,
                        ranks: vec![],
                    }),
                    class_index: Some(7),
                    confidence: Some(88.0),
                    candidates: vec![],
                    failure: RecognitionFailureStage::None,
                    source: SubjectSource::Auto,
                    verified: false,
                },
                SubjectRecognition {
                    index: 1,
                    bbox: BBox::new(0.6, 0.2, 0.9, 0.6),
                    taxon: Some(TaxonMatch {
                        taxon_id: Some(2),
                        cn_name: "大山雀".into(),
                        latin_name: "Parus major".into(),
                        cn_level: CnLevel::Species,
                        ranks: vec![],
                    }),
                    class_index: Some(8),
                    confidence: Some(77.0),
                    candidates: vec![],
                    failure: RecognitionFailureStage::None,
                    source: SubjectSource::ManualRegion,
                    verified: true,
                },
            ],
        };
        let mut cm = CaptureMeta::from(&Capture {
            base_name: "DSC_0001".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/DSC_0001.jpg"),
                format: ImageFormat::Jpeg,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.subjects.len(), 2);
        assert_eq!(cm.subjects[0].display_name, "乌鸫");
        assert_eq!(cm.subjects[1].display_name, "大山雀");
        assert_eq!(cm.subjects[1].confidence, Some(77.0));
        // 主主体字段仍是 subjects[0]（乌鸫）
        assert_eq!(cm.taxon_name.as_deref(), Some("乌鸫"));
    }

    #[test]
    fn test_enrich_with_recognition_unrecognized_has_no_bird_fields() {
        let rec = Recognition {
            status: RecognitionStatus::Unrecognized,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Detection,
            recognized_at: "2026-07-28T12:00:00Z".into(),
            subjects: vec![],
        };
        let mut cm = CaptureMeta::from(&Capture {
            base_name: "DSC_0002".into(),
            source_files: vec![SourceFile {
                path: std::path::PathBuf::from("/photos/DSC_0002.jpg"),
                format: ImageFormat::Jpeg,
                file_size: Some(1024),
            }],
            primary_index: 0,
        });
        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.taxon_name, None);
        assert_eq!(cm.recognition_status, Some(RecognitionStatus::Unrecognized));
        assert_eq!(cm.taxon_bbox, None);
        // 失败阶段落进摘要：信息栏靠它把「未识别」说成「检测异常」（§9.7，todo #13.5）
        assert_eq!(cm.failure_stage, Some(RecognitionFailureStage::Detection));
        assert_eq!(cm.failure_stage.unwrap().user_message(), "检测异常");
        assert!(cm.candidates.is_empty());
    }

    #[test]
    fn test_enrich_with_recognition_carries_top3_candidates() {
        let mk = |class_index: u32, confidence: f32| TaxonCandidate {
            class_index,
            confidence,
            taxon: None,
        };
        let rec = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            // 4 个候选 → 摘要只带最近 3 个（信息栏一行装得下）
            candidates: vec![mk(1, 61.5), mk(2, 55.0), mk(3, 44.0), mk(4, 30.0)],
            failure_stage: RecognitionFailureStage::Mapping,
            recognized_at: "2026-07-28T12:00:00Z".into(),
            subjects: vec![],
        };
        let mut cm = CaptureMeta::from_capture(
            &Capture {
                base_name: "DSC_0003".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.candidates.len(), 3, "候选截到 3 个");
        // 没落到物种上的候选（taxon = None）用原始类别号当占位名，不显示空白
        assert_eq!(cm.candidates[0].display_name, "类别 #1");
        assert_eq!(cm.candidates[0].confidence, Some(61.5));
        assert_eq!(cm.failure_stage.unwrap().user_message(), "名录映射失败");
    }

    #[test]
    fn test_sort_by_modified_serde_roundtrip() {
        let json = serde_json::to_string(&SortBy::Modified).expect("序列化失败");
        assert_eq!(json, "\"Modified\"");
        assert_eq!(
            serde_json::from_str::<SortBy>("\"Modified\"").expect("反序列化失败"),
            SortBy::Modified
        );
    }

    // ── M1 校核地基：serde 兼容 / SubjectSummary / merge_recognition / 变更纯函数 ──

    fn taxon_sp(id: Option<i64>, cn: &str, latin: &str) -> TaxonMatch {
        TaxonMatch {
            taxon_id: id,
            cn_name: cn.to_string(),
            latin_name: latin.to_string(),
            cn_level: CnLevel::Species,
            ranks: vec![],
        }
    }

    fn subject_full(
        index: u32,
        bbox: BBox,
        cn: &str,
        latin: &str,
        confidence: Option<f32>,
        source: SubjectSource,
        verified: bool,
    ) -> SubjectRecognition {
        SubjectRecognition {
            index,
            bbox,
            taxon: Some(taxon_sp(Some(index as i64 + 1), cn, latin)),
            class_index: Some(index + 10),
            confidence,
            candidates: vec![],
            failure: RecognitionFailureStage::None,
            source,
            verified,
        }
    }

    #[test]
    fn test_subject_recognition_legacy_json_defaults_source_and_verified() {
        // 旧版 JSON 不含 source 与 verified 字段 → serde(default) 回退 Auto + false
        let legacy_json = r#"{
            "index": 0,
            "bbox": {"x1": 0.1, "y1": 0.2, "x2": 0.5, "y2": 0.6},
            "taxon": {
                "taxonId": 1,
                "cnName": "白鹭",
                "latinName": "Egretta garzetta",
                "cnLevel": "species",
                "ranks": []
            },
            "classIndex": 7,
            "confidence": 82.5,
            "candidates": [],
            "failure": "None"
        }"#;
        let parsed: SubjectRecognition = serde_json::from_str(legacy_json).expect("旧 JSON 应反序列化成功");
        assert_eq!(parsed.source, SubjectSource::Auto);
        assert!(!parsed.verified);
        assert_eq!(parsed.taxon.as_ref().unwrap().cn_name, "白鹭");
    }

    #[test]
    fn test_subject_source_all_variants_serde_roundtrip() {
        for src in [
            SubjectSource::Auto,
            SubjectSource::ManualRegion,
            SubjectSource::Picked,
            SubjectSource::Manual,
        ] {
            let json = serde_json::to_string(&src).unwrap();
            let back: SubjectSource = serde_json::from_str(&json).unwrap();
            assert_eq!(back, src);
        }
        assert_eq!(SubjectSource::default(), SubjectSource::Auto);
    }

    #[test]
    fn test_append_subject_marks_manual_region() {
        let rec = base_rec().append_subject(subject(
            99,
            "Egretta garzetta",
            "白鹭",
            RecognitionFailureStage::None,
        ));
        assert_eq!(rec.subjects.len(), 2);
        assert_eq!(rec.subjects[0].source, SubjectSource::Auto);
        assert_eq!(rec.subjects[1].source, SubjectSource::ManualRegion);
        assert_eq!(rec.subjects[1].index, 1);
    }

    #[test]
    fn test_bbox_iou_and_area() {
        let a = BBox::new(0.0, 0.0, 0.4, 0.4);
        assert!((a.area() - 0.16).abs() < 1e-6);
        assert!((a.iou(&a) - 1.0).abs() < 1e-6);
        // 不相交
        let b = BBox::new(0.6, 0.6, 0.9, 0.9);
        assert_eq!(a.iou(&b), 0.0);
        // 退化空框
        let empty = BBox::new(0.5, 0.5, 0.5, 0.5);
        assert_eq!(a.iou(&empty), 0.0);
        // 半重叠：面积各 0.16，交集 0.2*0.4 = 0.08，并集 0.24，IoU = 1/3
        let half = BBox::new(0.2, 0.0, 0.6, 0.4);
        assert!((a.iou(&half) - (1.0 / 3.0)).abs() < 1e-5);
    }

    #[test]
    fn test_subject_summary_enrichment_and_needs_review_thresholds() {
        let mut cm = CaptureMeta::from_capture(
            &Capture {
                base_name: "FLOCK".into(),
                source_files: vec![],
                primary_index: 0,
            },
            0,
        );
        let mut s0 = subject_full(
            0,
            BBox::new(0.1, 0.1, 0.3, 0.3),
            "白鹭",
            "Egretta garzetta",
            Some(50.0), // 恰好等于阈值 50.0，且 gap = 5.0 >= 3.0 → 不需复核
            SubjectSource::Auto,
            false,
        );
        s0.candidates = vec![TaxonCandidate {
            class_index: 20,
            confidence: 45.0,
            taxon: Some(taxon_sp(Some(2), "中白鹭", "Ardea intermedia")),
        }];
        let mut s1 = subject_full(
            1,
            BBox::new(0.4, 0.1, 0.6, 0.3),
            "苍鹭",
            "Ardea cinerea",
            Some(49.9), // 低于 50.0 → 需复核
            SubjectSource::Auto,
            false,
        );
        s1.candidates = vec![TaxonCandidate {
            class_index: 21,
            confidence: 30.0,
            taxon: Some(taxon_sp(Some(3), "草鹭", "Ardea purpurea")),
        }];
        let mut s2 = subject_full(
            2,
            BBox::new(0.7, 0.1, 0.9, 0.3),
            "夜鹭",
            "Nycticorax nycticorax",
            Some(70.0), // 置信度高但 gap = 2.9 < 3.0 → 需复核
            SubjectSource::Auto,
            false,
        );
        s2.candidates = vec![TaxonCandidate {
            class_index: 22,
            confidence: 67.1,
            taxon: Some(taxon_sp(Some(4), "绿鹭", "Butorides striata")),
        }];
        let s3 = subject_full(
            3,
            BBox::new(0.1, 0.5, 0.3, 0.7),
            "牛背鹭",
            "Bubulcus ibis",
            Some(35.0), // 虽然低置信度，但已 verified → 不需复核
            SubjectSource::Picked,
            true,
        );
        let mut s4 = subject_full(
            4,
            BBox::new(0.5, 0.5, 0.7, 0.7),
            "",
            "",
            None,
            SubjectSource::Auto,
            false,
        );
        s4.taxon = None;
        s4.failure = RecognitionFailureStage::Classification; // 失败主体 → 需复核

        let rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: s0.taxon.clone(),
            class_index: s0.class_index,
            confidence: s0.confidence,
            bbox: Some(s0.bbox),
            candidates: s0.candidates.clone(),
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-24T00:00:00Z".into(),
            subjects: vec![s0, s1, s2, s3, s4],
        };

        cm.enrich_with_recognition(&rec);
        assert_eq!(cm.subjects.len(), 5);
        assert_eq!(cm.subjects[0].index, 0);
        assert_eq!(cm.subjects[0].bbox, BBox::new(0.1, 0.1, 0.3, 0.3));
        assert_eq!(cm.subjects[0].source, SubjectSource::Auto);
        assert!(!cm.subjects[0].verified);
        assert_eq!(cm.subjects[0].gap_to_runner_up, Some(5.0));
        assert_eq!(cm.subjects[0].candidates.len(), 1);
        assert_eq!(cm.subjects[0].candidates[0].display_name, "中白鹭");
        assert_eq!(cm.subjects[0].candidates[0].latin_name, "Ardea intermedia");

        assert!(!cm.subjects[0].needs_review(50.0, 3.0), "50.0 边界与 gap=5.0 无需复核");
        assert!(cm.subjects[1].needs_review(50.0, 3.0), "49.9 < 50.0 需复核");
        assert!(cm.subjects[2].needs_review(50.0, 3.0), "gap 2.9 < 3.0 需复核");
        assert!(!cm.subjects[2].needs_review(50.0, 2.9), "gap 恰好等于阈值无需复核");
        assert!(!cm.subjects[3].needs_review(50.0, 3.0), "已 verified 无需复核");
        assert!(cm.subjects[4].needs_review(50.0, 3.0), "failure != None 需复核");

        assert_eq!(cm.needs_review_count(50.0, 3.0), 3);
        assert!(cm.has_subject_needing_review(50.0, 3.0));
        assert_eq!(cm.min_unverified_confidence(), Some(-1.0));
    }

    #[test]
    fn test_merge_recognition_preserves_manual_drops_overlapped_auto_and_merges_rest() {
        let box_manual = BBox::new(0.10, 0.10, 0.40, 0.40);
        let box_auto_old = BBox::new(0.60, 0.10, 0.90, 0.40);
        let box_verified_auto = BBox::new(0.10, 0.60, 0.40, 0.90);

        let old = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(taxon_sp(Some(1), "老自动", "Old auto")),
            class_index: Some(1),
            confidence: Some(60.0),
            bbox: Some(box_auto_old),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-01T00:00:00Z".into(),
            subjects: vec![
                // 未确认的 Auto → 不保留
                subject_full(0, box_auto_old, "老自动", "Old auto", Some(60.0), SubjectSource::Auto, false),
                // 手定 Manual → 保留
                subject_full(1, box_manual, "手定白鹭", "Egretta garzetta", None, SubjectSource::Manual, true),
                // 已确认的 Auto（verified=true）→ 保留
                subject_full(2, box_verified_auto, "已确认苍鹭", "Ardea cinerea", Some(78.0), SubjectSource::Auto, true),
            ],
        };

        // 新识别产出 3 个 Auto 框：
        // - 一个与手定框高度重叠（IoU >= 0.5）→ 必须丢弃
        // - 一个与旧未确认框重合（IoU 与保留框 = 0）→ 并入
        // - 一个全新位置 → 并入
        let overlap_manual = BBox::new(0.11, 0.11, 0.41, 0.41);
        assert!(box_manual.iou(&overlap_manual) >= MERGE_IOU_THRESHOLD);
        let box_fresh = BBox::new(0.60, 0.60, 0.90, 0.90);

        let new_rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(taxon_sp(Some(9), "新错认", "Wrong sp")),
            class_index: Some(9),
            confidence: Some(92.0),
            bbox: Some(overlap_manual),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-24T00:00:00Z".into(),
            subjects: vec![
                subject_full(0, overlap_manual, "新错认", "Wrong sp", Some(92.0), SubjectSource::Auto, false),
                subject_full(1, box_auto_old, "新大嘴乌鸦", "Corvus macrorhynchos", Some(85.0), SubjectSource::Auto, false),
                subject_full(2, box_fresh, "新夜鹭", "Nycticorax nycticorax", Some(77.0), SubjectSource::Auto, false),
            ],
        };

        let merged = merge_recognition(Some(&old), new_rec);
        assert_eq!(merged.subjects.len(), 4);
        assert_eq!(
            merged.subjects.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "序号必须重新连续编号"
        );
        assert_eq!(merged.subjects[0].taxon.as_ref().unwrap().cn_name, "手定白鹭");
        assert_eq!(merged.subjects[1].taxon.as_ref().unwrap().cn_name, "已确认苍鹭");
        assert_eq!(merged.subjects[2].taxon.as_ref().unwrap().cn_name, "新大嘴乌鸦");
        assert_eq!(merged.subjects[3].taxon.as_ref().unwrap().cn_name, "新夜鹭");
        // 顶层同步自 subjects[0]
        assert_eq!(merged.taxon.as_ref().unwrap().cn_name, "手定白鹭");
        assert_eq!(merged.bbox, Some(box_manual));
        assert_eq!(merged.status, RecognitionStatus::Confirmed);
    }

    #[test]
    fn test_merge_recognition_edge_cases() {
        // 1. old = None → 直接采用 new 并连续编号
        let new_rec = base_rec();
        let merged = merge_recognition(None, new_rec);
        assert_eq!(merged.subjects.len(), 1);
        assert_eq!(merged.subjects[0].index, 0);
        assert_eq!(merged.status, RecognitionStatus::Confirmed);

        // 2. old 有 ManualRegion，新识别为空（Unrecognized）→ 人工主体仍被完整保留
        let old = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(taxon_sp(Some(5), "框选翠鸟", "Alcedo atthis")),
            class_index: Some(5),
            confidence: Some(81.0),
            bbox: Some(BBox::new(0.2, 0.2, 0.5, 0.5)),
            candidates: vec![],
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-10-01T00:00:00Z".into(),
            subjects: vec![subject_full(
                0,
                BBox::new(0.2, 0.2, 0.5, 0.5),
                "框选翠鸟",
                "Alcedo atthis",
                Some(81.0),
                SubjectSource::ManualRegion,
                false,
            )],
        };
        let empty_new = Recognition {
            status: RecognitionStatus::Unrecognized,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Detection,
            recognized_at: "2026-10-24T00:00:00Z".into(),
            subjects: vec![],
        };
        let merged = merge_recognition(Some(&old), empty_new);
        assert_eq!(merged.subjects.len(), 1);
        assert_eq!(merged.status, RecognitionStatus::Confirmed);
        assert_eq!(merged.taxon.as_ref().unwrap().cn_name, "框选翠鸟");

        // 3. 无保留主体 + 新识别为 Assets 失败 → 保留 Assets 失败阶段不被覆盖为 Detection
        let assets_fail = Recognition {
            status: RecognitionStatus::NeedsReview,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: vec![],
            failure_stage: RecognitionFailureStage::Assets,
            recognized_at: "2026-10-24T00:00:00Z".into(),
            subjects: vec![],
        };
        let merged = merge_recognition(None, assets_fail);
        assert_eq!(merged.status, RecognitionStatus::NeedsReview);
        assert_eq!(merged.failure_stage, RecognitionFailureStage::Assets);
    }

    #[test]
    fn test_pick_subject_candidate_swaps_top1_and_syncs_top_level() {
        let mut rec = base_rec();
        rec.subjects[0].candidates = vec![
            TaxonCandidate {
                class_index: 11,
                confidence: 65.0,
                taxon: Some(taxon_sp(Some(11), "短耳鸮", "Asio flammeus")),
            },
            TaxonCandidate {
                class_index: 12,
                confidence: 52.0,
                taxon: None, // 未映射候选不可选
            },
        ];

        // 越界与未映射候选均拒绝
        assert!(!rec.pick_subject_candidate(99, 0));
        assert!(!rec.pick_subject_candidate(0, 5));
        assert!(!rec.pick_subject_candidate(0, 1));

        // 正常改判为候选 0（短耳鸮）
        assert!(rec.pick_subject_candidate(0, 0));
        assert_eq!(rec.subjects[0].source, SubjectSource::Picked);
        assert!(rec.subjects[0].verified);
        assert_eq!(rec.subjects[0].taxon.as_ref().unwrap().cn_name, "短耳鸮");
        assert_eq!(rec.subjects[0].confidence, Some(65.0));
        assert_eq!(rec.subjects[0].class_index, Some(11));
        // 顶层随之更新
        assert_eq!(rec.taxon.as_ref().unwrap().cn_name, "短耳鸮");
        assert_eq!(rec.confidence, Some(65.0));
        // 原 Top-1（长耳鸮 80.0）换回候选首位，便于误点切回
        assert_eq!(rec.subjects[0].candidates[0].taxon.as_ref().unwrap().cn_name, "长耳鸮");
        assert_eq!(rec.subjects[0].candidates[0].confidence, 80.0);
    }

    #[test]
    fn test_set_subject_manual_taxon_and_verified() {
        let mut rec = base_rec();
        rec.subjects[0].failure = RecognitionFailureStage::Classification;
        rec.subjects[0].candidates = vec![TaxonCandidate {
            class_index: 9,
            confidence: 40.0,
            taxon: None,
        }];
        rec.status = RecognitionStatus::NeedsReview;
        rec.failure_stage = RecognitionFailureStage::Classification;

        assert!(!rec.set_subject_manual_taxon(5, taxon_sp(Some(100), "白鹭", "Egretta garzetta")));
        assert!(rec.set_subject_manual_taxon(0, taxon_sp(Some(100), "白鹭", "Egretta garzetta")));
        let s = &rec.subjects[0];
        assert_eq!(s.source, SubjectSource::Manual);
        assert!(s.verified);
        assert_eq!(s.confidence, None);
        assert_eq!(s.class_index, None);
        assert!(s.candidates.is_empty());
        assert_eq!(s.failure, RecognitionFailureStage::None);
        assert_eq!(rec.taxon.as_ref().unwrap().cn_name, "白鹭");
        assert_eq!(rec.confidence, None);
        assert_eq!(rec.status, RecognitionStatus::Confirmed);
        assert_eq!(rec.failure_stage, RecognitionFailureStage::None);

        // 切换 verified
        assert!(!rec.set_subject_verified(9, false));
        assert!(rec.set_subject_verified(0, false));
        assert!(!rec.subjects[0].verified);
        assert!(rec.set_subject_verified(0, true));
        assert!(rec.subjects[0].verified);
    }

    #[test]
    fn test_remove_subject_renumbers_promotes_primary_and_handles_empty() {
        let mut rec = base_rec().append_subject(subject(
            1,
            "Egretta garzetta",
            "白鹭",
            RecognitionFailureStage::None,
        ));
        assert_eq!(rec.subjects.len(), 2);
        assert!(!rec.remove_subject(99));

        // 删掉主主体 0 → 原主体 1 递补为 0，顶层同步更新为白鹭
        assert!(rec.remove_subject(0));
        assert_eq!(rec.subjects.len(), 1);
        assert_eq!(rec.subjects[0].index, 0);
        assert_eq!(rec.subjects[0].taxon.as_ref().unwrap().cn_name, "白鹭");
        assert_eq!(rec.taxon.as_ref().unwrap().cn_name, "白鹭");
        assert_eq!(rec.status, RecognitionStatus::Confirmed);

        // 删掉最后一个主体 → 清空顶层，状态回到 Unrecognized(Detection)
        assert!(rec.remove_subject(0));
        assert!(rec.subjects.is_empty());
        assert!(rec.taxon.is_none());
        assert!(rec.bbox.is_none());
        assert_eq!(rec.status, RecognitionStatus::Unrecognized);
        assert_eq!(rec.failure_stage, RecognitionFailureStage::Detection);
    }

    #[test]
    fn test_recognition_filter_needs_review_subject_str_serde_and_label() {
        for f in [
            RecognitionFilter::All,
            RecognitionFilter::Confirmed,
            RecognitionFilter::NeedsReview,
            RecognitionFilter::NeedsReviewSubject,
            RecognitionFilter::Unrecognized,
            RecognitionFilter::NotRecognized,
        ] {
            assert_eq!(RecognitionFilter::from_str(f.as_str()), Some(f));
            let json = serde_json::to_string(&f).expect("序列化失败");
            let back: RecognitionFilter = serde_json::from_str(&json).expect("反序列化失败");
            assert_eq!(back, f);
            assert!(!f.label().is_empty());
        }
        assert_eq!(
            RecognitionFilter::NeedsReviewSubject.as_str(),
            "needs_review_subject"
        );
        assert_eq!(RecognitionFilter::NeedsReviewSubject.label(), "待复核主体");
        assert_eq!(RecognitionFilter::from_str("unknown"), None);

        let mut fc = FilterCriteria::default();
        assert!(!fc.has_active_filter());
        fc.recognition_filter = RecognitionFilter::NeedsReviewSubject;
        assert!(fc.has_active_filter());
    }

    #[test]
    fn test_sort_by_lowest_confidence_str_and_serde() {
        for s in [
            SortBy::FileName,
            SortBy::DateTaken,
            SortBy::FileSize,
            SortBy::Rating,
            SortBy::Modified,
            SortBy::LowestConfidence,
        ] {
            assert_eq!(SortBy::from_str(s.as_str()), Some(s));
            let json = serde_json::to_string(&s).expect("序列化失败");
            let back: SortBy = serde_json::from_str(&json).expect("反序列化失败");
            assert_eq!(back, s);
        }
        assert_eq!(SortBy::LowestConfidence.as_str(), "lowest_confidence");
        assert_eq!(
            SortBy::from_str("lowest_confidence"),
            Some(SortBy::LowestConfidence)
        );
        assert_eq!(SortBy::from_str("invalid"), None);
    }

    #[test]
    fn test_crop_params_identity_sanitized_and_dimensions() {
        let def = CropParams::default();
        assert!(def.is_identity());
        assert_eq!(def.cache_hash(), 0);
        assert_eq!(def.oriented_dimensions(6000, 4000), (6000, 4000));
        assert_eq!(def.output_dimensions(6000, 4000), (6000, 4000));

        // 仅切换锁定标志仍算恒等裁切且不改变 cache_hash
        let unlocked = CropParams {
            aspect_locked: false,
            aspect_ratio: Some(1.5),
            ..Default::default()
        };
        assert!(unlocked.is_identity());
        assert_eq!(unlocked.cache_hash(), 0);

        // 旋转 90° 后宽高互换，输出尺寸同步换算
        let turned = CropParams {
            left: 0.1,
            top: 0.2,
            right: 0.6,
            bottom: 0.7,
            quarter_turns: 5,
            angle: f32::NAN,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(turned.quarter_turns, 1);
        assert_eq!(turned.angle, 0.0);
        assert!(!turned.is_identity());
        assert_ne!(turned.cache_hash(), 0);
        assert_eq!(turned.oriented_dimensions(6000, 4000), (4000, 6000));
        assert_eq!(turned.output_dimensions(6000, 4000), (2000, 3000));

        // AdjustParams 组合判断：仅裁切非恒等也算非中性
        let mut p = AdjustParams::default();
        assert!(p.is_neutral());
        assert!(p.is_tone_neutral());
        p.crop = turned;
        assert!(p.is_tone_neutral());
        assert!(!p.is_neutral());

        let tone_src = AdjustParams {
            exposure: 0.6,
            contrast: 15,
            ..Default::default()
        };
        let merged = p.with_tone_from(&tone_src);
        assert_eq!(merged.exposure, 0.6);
        assert_eq!(merged.contrast, 15);
        assert_eq!(merged.crop, turned);
    }
}
