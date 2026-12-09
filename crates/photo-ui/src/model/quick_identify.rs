//! 快速识图（临时识图弹窗）纯逻辑（无 IO、无 UI 依赖、可单测）。
//!
//! 覆盖：
//! - 图片来源标识与展示命名
//! - 物种名一键复制文本格式化（单主体 / 全图多主体）
//! - 内存手动拉框识别结果合并（不写 folder_db / global.db）
//! - 舞台主体框命中检测
//! - 剪贴板文本 / URI 列表路径解析（含 UTF-8 百分号解码）
//! - 会话临时历史定容截断与淘汰项回传

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use photo_domain::{
    BBox, CnLevel, ImageFormat, Recognition, RecognitionFailureStage, RecognitionStatus,
    SubjectRecognition, SubjectSource, TaxonMatch,
};

/// 快速识图会话临时历史上限（内存中保留，不落盘）。
pub const MAX_QUICK_IDENTIFY_HISTORY: usize = 16;

/// 快速识图图片来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickIdentifySource {
    /// 系统剪贴板中的图片像素/编码字节（如微信截图、浏览器右键复制图片）
    ClipboardImage,
    /// 系统剪贴板中的本地图片文件（文件管理器 Ctrl+C / URI 列表）
    ClipboardFile(PathBuf),
    /// 通过文件选择对话框打开的本地图片
    LocalFile(PathBuf),
    /// 拖入快速识图弹窗的本地图片
    DroppedFile(PathBuf),
}

impl QuickIdentifySource {
    /// 来源短徽标文本。
    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::ClipboardImage => "剪贴板",
            Self::ClipboardFile(_) => "剪贴板文件",
            Self::LocalFile(_) => "本地文件",
            Self::DroppedFile(_) => "拖入文件",
        }
    }

    /// 展示用名称（文件取文件名，剪贴板像素取带时间的默认名称）。
    pub fn display_name(&self, fallback_time: &str) -> String {
        match self {
            Self::ClipboardImage => format!("剪贴板图片 {fallback_time}"),
            Self::ClipboardFile(p) | Self::LocalFile(p) | Self::DroppedFile(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
        }
    }

    /// 若来源对应本地文件则返回其路径。
    pub fn file_path(&self) -> Option<&Path> {
        match self {
            Self::ClipboardImage => None,
            Self::ClipboardFile(p) | Self::LocalFile(p) | Self::DroppedFile(p) => Some(p.as_path()),
        }
    }
}

/// 格式化一键复制的物种名文本：
/// - 种级中文名与学名均存在 → `中文名 拉丁学名`（方便直接粘贴回微信/社群讨论）
/// - 否则复用 `TaxonMatch::display_name()`（含属/科级拼接或纯学名回落）
pub fn format_species_copy_text(taxon: &TaxonMatch) -> String {
    if !taxon.cn_name.is_empty()
        && !taxon.latin_name.is_empty()
        && taxon.cn_level == CnLevel::Species
    {
        format!("{} {}", taxon.cn_name, taxon.latin_name)
    } else {
        taxon.display_name()
    }
}

/// 格式化多主体场景下的「复制全部物种」文本：按主体顺序去重并用 `"、"` 连接。
pub fn format_all_subjects_copy_text(subjects: &[SubjectRecognition]) -> String {
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for s in subjects {
        let Some(taxon) = s.taxon.as_ref() else {
            continue;
        };
        let text = format_species_copy_text(taxon);
        if !text.is_empty() && seen.insert(text.clone()) {
            parts.push(text);
        }
    }
    parts.join("、")
}

/// 将手动框选识别结果合并进当前内存 `Recognition`，并返回新追加的主体 `index`。
///
/// 不触碰任何磁盘数据库，完全在内存里维护多主体与顶层兜底摘要。
pub fn merge_manual_subject(
    existing: Option<&Recognition>,
    region_rec: Recognition,
    bbox: BBox,
) -> (Recognition, u32) {
    let mut subject = region_rec
        .subjects
        .into_iter()
        .next()
        .unwrap_or(SubjectRecognition {
            index: 0,
            bbox,
            taxon: region_rec.taxon.clone(),
            class_index: region_rec.class_index,
            confidence: region_rec.confidence,
            candidates: region_rec.candidates.clone(),
            failure: region_rec.failure_stage,
            source: SubjectSource::ManualRegion,
            verified: false,
        });
    subject.bbox = bbox;
    subject.source = SubjectSource::ManualRegion;
    subject.verified = false;

    let mut base = existing.cloned().unwrap_or(Recognition {
        status: region_rec.status,
        taxon: None,
        class_index: None,
        confidence: None,
        bbox: None,
        candidates: Vec::new(),
        failure_stage: region_rec.failure_stage,
        recognized_at: region_rec.recognized_at.clone(),
        subjects: Vec::new(),
    });

    let next_index = base
        .subjects
        .iter()
        .map(|s| s.index)
        .max()
        .map(|m| m + 1)
        .unwrap_or(0);
    subject.index = next_index;

    let has_taxon = subject.taxon.is_some();
    if base.taxon.is_none() && has_taxon {
        base.taxon = subject.taxon.clone();
        base.class_index = subject.class_index;
        base.confidence = subject.confidence;
        base.bbox = Some(subject.bbox);
        base.candidates = subject.candidates.clone();
        base.failure_stage = RecognitionFailureStage::None;
    }
    if has_taxon {
        base.status = RecognitionStatus::Confirmed;
    }
    if base.recognized_at.is_empty() {
        base.recognized_at = region_rec.recognized_at;
    }
    base.subjects.push(subject);
    (base, next_index)
}

/// 在快速识图舞台上命中包含归一化坐标 `(norm_x, norm_y)` 的主体框（重叠时面积最小者优先）。
pub fn hit_test_quick_subject(
    subjects: &[SubjectRecognition],
    norm_x: f32,
    norm_y: f32,
) -> Option<u32> {
    subjects
        .iter()
        .filter(|s| {
            norm_x >= s.bbox.x1
                && norm_x <= s.bbox.x2
                && norm_y >= s.bbox.y1
                && norm_y <= s.bbox.y2
        })
        .min_by(|a, b| {
            let area_a = (a.bbox.x2 - a.bbox.x1).max(0.0) * (a.bbox.y2 - a.bbox.y1).max(0.0);
            let area_b = (b.bbox.x2 - b.bbox.x1).max(0.0) * (b.bbox.y2 - b.bbox.y1).max(0.0);
            area_a
                .partial_cmp(&area_b)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|s| s.index)
}

/// 从 `file://` URI 解码本地路径（支持 UTF-8 百分号编码与 Windows `/C:/...` 前缀）。
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let path_part = if let Some(after_local) = rest.strip_prefix("localhost/") {
        format!("/{after_local}")
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        return None;
    };
    let decoded = percent_decode_utf8(&path_part)?;
    #[cfg(windows)]
    let normalized = {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            decoded[1..].to_string()
        } else {
            decoded
        }
    };
    #[cfg(not(windows))]
    let normalized = decoded;
    if normalized.is_empty() {
        return None;
    }
    Some(PathBuf::from(normalized))
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// 路径是否为本应用可视图格式（按扩展名判断）。
pub fn is_viewable_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ImageFormat::is_viewable(&ext.to_lowercase()))
}

/// 解析 `text/uri-list` 原始字节中的本地可视图路径列表（忽略注释行与非图片路径）。
pub fn parse_uri_list_paths(raw: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(raw);
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(decode_file_uri)
        .filter(|p| is_viewable_image_path(p))
        .collect()
}

/// 从剪贴板文本中解析单张本地可视图路径（支持 `file://` URI 与带引号的绝对/相对路径）。
pub fn parse_clipboard_image_path(text: &str) -> Option<PathBuf> {
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(trimmed);
        let candidate = if unquoted.starts_with("file://") {
            decode_file_uri(unquoted)?
        } else {
            PathBuf::from(unquoted)
        };
        if is_viewable_image_path(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// 将新条目插入列表头部并维持最大容量 `cap`，返回被淘汰的旧条目（供释放 GPU 资源）。
pub fn push_capped_front<T>(items: &mut Vec<T>, item: T, cap: usize) -> Vec<T> {
    items.insert(0, item);
    if cap == 0 {
        return std::mem::take(items);
    }
    if items.len() > cap {
        items.split_off(cap)
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_taxon(cn: &str, latin: &str, level: CnLevel) -> TaxonMatch {
        TaxonMatch {
            taxon_id: Some(1),
            cn_name: cn.to_string(),
            latin_name: latin.to_string(),
            cn_level: level,
            ranks: Vec::new(),
        }
    }

    fn sample_subject(index: u32, bbox: BBox, taxon: Option<TaxonMatch>) -> SubjectRecognition {
        SubjectRecognition {
            index,
            bbox,
            taxon,
            class_index: Some(index),
            confidence: Some(75.0),
            candidates: Vec::new(),
            failure: RecognitionFailureStage::None,
            source: SubjectSource::Auto,
            verified: false,
        }
    }

    #[test]
    fn test_format_species_copy_text_handles_species_genus_and_latin_only() {
        let sp = sample_taxon("白头鹎", "Pycnonotus sinensis", CnLevel::Species);
        assert_eq!(format_species_copy_text(&sp), "白头鹎 Pycnonotus sinensis");

        let genus = sample_taxon("鹎属", "Pycnonotus sp.", CnLevel::Genus);
        assert_eq!(format_species_copy_text(&genus), "鹎属 Pycnonotus sp.");

        let latin_only = sample_taxon("", "Passer montanus", CnLevel::Missing);
        assert_eq!(format_species_copy_text(&latin_only), "Passer montanus");
    }

    #[test]
    fn test_format_all_subjects_copy_text_deduplicates_in_order() {
        let subjects = vec![
            sample_subject(
                0,
                BBox::new(0.1, 0.1, 0.3, 0.3),
                Some(sample_taxon("白头鹎", "Pycnonotus sinensis", CnLevel::Species)),
            ),
            sample_subject(
                1,
                BBox::new(0.4, 0.1, 0.6, 0.3),
                Some(sample_taxon("白头鹎", "Pycnonotus sinensis", CnLevel::Species)),
            ),
            sample_subject(
                2,
                BBox::new(0.7, 0.1, 0.9, 0.3),
                Some(sample_taxon("麻雀", "Passer montanus", CnLevel::Species)),
            ),
            sample_subject(3, BBox::new(0.1, 0.5, 0.2, 0.6), None),
        ];
        assert_eq!(
            format_all_subjects_copy_text(&subjects),
            "白头鹎 Pycnonotus sinensis、麻雀 Passer montanus"
        );
    }

    #[test]
    fn test_merge_manual_subject_appends_and_fills_missing_top_level() {
        let crow = sample_taxon("大嘴乌鸦", "Corvus macrorhynchos", CnLevel::Species);
        let region_rec = Recognition {
            status: RecognitionStatus::Confirmed,
            taxon: Some(crow.clone()),
            class_index: Some(12),
            confidence: Some(81.0),
            bbox: Some(BBox::new(0.2, 0.2, 0.4, 0.4)),
            candidates: Vec::new(),
            failure_stage: RecognitionFailureStage::None,
            recognized_at: "2026-12-09T10:00:00Z".to_string(),
            subjects: vec![sample_subject(
                0,
                BBox::new(0.2, 0.2, 0.4, 0.4),
                Some(crow.clone()),
            )],
        };

        let existing = Recognition {
            status: RecognitionStatus::Unrecognized,
            taxon: None,
            class_index: None,
            confidence: None,
            bbox: None,
            candidates: Vec::new(),
            failure_stage: RecognitionFailureStage::Detection,
            recognized_at: "2026-12-09T09:59:00Z".to_string(),
            subjects: Vec::new(),
        };

        let target_bbox = BBox::new(0.3, 0.3, 0.6, 0.6);
        let (merged, idx) = merge_manual_subject(Some(&existing), region_rec, target_bbox);
        assert_eq!(idx, 0);
        assert_eq!(merged.status, RecognitionStatus::Confirmed);
        assert_eq!(merged.taxon.as_ref().map(|t| t.cn_name.as_str()), Some("大嘴乌鸦"));
        assert_eq!(merged.subjects.len(), 1);
        assert_eq!(merged.subjects[0].source, SubjectSource::ManualRegion);
        assert_eq!(merged.subjects[0].bbox, target_bbox);
    }

    #[test]
    fn test_hit_test_quick_subject_prefers_smallest_overlapping_box() {
        let subjects = vec![
            sample_subject(0, BBox::new(0.0, 0.0, 0.8, 0.8), None),
            sample_subject(1, BBox::new(0.2, 0.2, 0.4, 0.4), None),
        ];
        assert_eq!(hit_test_quick_subject(&subjects, 0.3, 0.3), Some(1));
        assert_eq!(hit_test_quick_subject(&subjects, 0.7, 0.7), Some(0));
        assert_eq!(hit_test_quick_subject(&subjects, 0.9, 0.9), None);
    }

    #[test]
    fn test_parse_uri_list_and_clipboard_path_handle_cjk_and_quotes() {
        let raw = b"# comment\r\nfile:///home/huang/%E5%9B%BE%E7%89%87/%E7%99%BD%E5%A4%B4%E9%B9%8E%2001.jpg\r\nfile:///tmp/notes.txt\r\n";
        let paths = parse_uri_list_paths(raw);
        assert_eq!(paths, vec![PathBuf::from("/home/huang/图片/白头鹎 01.jpg")]);

        assert_eq!(
            parse_clipboard_image_path("  \"/tmp/测试 鸟图.png\" \n"),
            Some(PathBuf::from("/tmp/测试 鸟图.png"))
        );
        assert_eq!(
            parse_clipboard_image_path("file:///tmp/a%23b.webp"),
            Some(PathBuf::from("/tmp/a#b.webp"))
        );
        assert_eq!(parse_clipboard_image_path("/tmp/readme.md"), None);
    }

    #[test]
    fn test_push_capped_front_returns_evicted_tail() {
        let mut items = vec![2, 1];
        let evicted = push_capped_front(&mut items, 3, 2);
        assert_eq!(items, vec![3, 2]);
        assert_eq!(evicted, vec![1]);
    }
}
