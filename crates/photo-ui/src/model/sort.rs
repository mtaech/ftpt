//! 排序比较纯逻辑（对应 §4.2）。

use std::cmp::Ordering;

use photo_domain::{CaptureMeta, SortBy, SortDirection};

use super::filter::{FilterCriteria, filter_captures, rating_value};

/// 两条拍摄记录的比较器
pub fn compare_captures(sort_by: SortBy, a: &CaptureMeta, b: &CaptureMeta) -> Ordering {
    match sort_by {
        SortBy::FileName => a.base_name.to_lowercase().cmp(&b.base_name.to_lowercase()),
        SortBy::DateTaken => {
            let da = a.date_taken.as_deref().unwrap_or("");
            let db = b.date_taken.as_deref().unwrap_or("");
            da.cmp(db)
        }
        SortBy::FileSize => {
            let sa = a.file_size.unwrap_or(0);
            let sb = b.file_size.unwrap_or(0);
            sa.cmp(&sb)
        }
        SortBy::Rating => rating_value(a.rating).cmp(&rating_value(b.rating)),
        SortBy::Modified => match (&a.date_taken, &b.date_taken) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(ta), Some(tb)) => ta.cmp(tb),
        },
        SortBy::LowestConfidence => match (
            a.min_unverified_confidence(),
            b.min_unverified_confidence(),
        ) {
            (Some(ca), Some(cb)) => ca.total_cmp(&cb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
    }
}

/// 过滤 + 排序 -> display_order（即 captures.items 的下标数组）
pub fn apply_filter_and_sort(
    items: &[CaptureMeta],
    criteria: &FilterCriteria,
    sort_by: SortBy,
    sort_direction: SortDirection,
) -> Vec<usize> {
    let mut indices = filter_captures(items, criteria);

    // 稳定排序（同键保持 display 原序）
    indices.sort_by(|&a, &b| {
        if sort_by == SortBy::LowestConfidence {
            // 无主体或全已确认始终沉底，仅在均有未确认主体时按方向排序
            return match (
                items[a].min_unverified_confidence(),
                items[b].min_unverified_confidence(),
            ) {
                (Some(ca), Some(cb)) => {
                    let cmp = ca.total_cmp(&cb);
                    match sort_direction {
                        SortDirection::Ascending => cmp,
                        SortDirection::Descending => cmp.reverse(),
                    }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
        }
        let cmp = compare_captures(sort_by, &items[a], &items[b]);
        match sort_direction {
            SortDirection::Ascending => cmp,
            SortDirection::Descending => cmp.reverse(),
        }
    });

    indices
}
// ── 筛选栏下拉选项（排序方式 / 网格列数）──

/// 排序方式下拉选项：(value = 机器可读稳定值，label = 中文名)。
/// 顺序 = 下拉里的显示顺序。
pub const SORT_OPTIONS: [(&str, &str); 6] = [
    ("file_name", "文件名"),
    ("date_taken", "拍摄时间"),
    ("file_size", "文件大小"),
    ("rating", "星级评分"),
    ("modified", "修改时间"),
    ("lowest_confidence", "最低相似度"),
];

/// 排序方式 → 下拉 value
pub fn sort_by_value(sort: SortBy) -> &'static str {
    match sort {
        SortBy::FileName => "file_name",
        SortBy::DateTaken => "date_taken",
        SortBy::FileSize => "file_size",
        SortBy::Rating => "rating",
        SortBy::Modified => "modified",
        SortBy::LowestConfidence => "lowest_confidence",
    }
}

/// 下拉 value → 排序方式；未知值回退「文件名」（下拉数据坏掉也不至于乱排）
pub fn sort_by_from_value(value: &str) -> SortBy {
    SORT_OPTIONS
        .iter()
        .find(|(v, _)| *v == value)
        .map(|(v, _)| match *v {
            "date_taken" => SortBy::DateTaken,
            "file_size" => SortBy::FileSize,
            "rating" => SortBy::Rating,
            "modified" => SortBy::Modified,
            "lowest_confidence" => SortBy::LowestConfidence,
            _ => SortBy::FileName,
        })
        .unwrap_or(SortBy::FileName)
}

/// 网格列数下拉选项（value = 列数字符串，label = "N 列"）
pub const GRID_COL_OPTIONS: [(&str, &str); 4] =
    [("2", "2 列"), ("3", "3 列"), ("4", "4 列"), ("5", "5 列")];

/// 下拉 value → 列数；钳制到 2–5，非法值回退 4
pub fn grid_columns_from_value(value: &str) -> usize {
    value.parse::<usize>().map(|c| c.clamp(2, 5)).unwrap_or(4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{Capture, ImageFormat, RecognitionFailureStage, SourceFile, SubjectSummary};
    use std::path::PathBuf;

    fn make_meta(name: &str, subjects: Vec<SubjectSummary>) -> CaptureMeta {
        let mut meta = CaptureMeta::from_capture(
            &Capture {
                base_name: name.into(),
                source_files: vec![SourceFile {
                    path: PathBuf::from(format!("/photos/{name}.jpg")),
                    format: ImageFormat::Jpeg,
                    file_size: Some(1024),
                }],
                primary_index: 0,
            },
            0,
        );
        meta.subjects = subjects;
        meta
    }

    fn subj(confidence: Option<f32>, verified: bool, failure: RecognitionFailureStage) -> SubjectSummary {
        SubjectSummary {
            confidence,
            verified,
            failure,
            ..SubjectSummary::default()
        }
    }

    #[test]
    fn test_sort_by_lowest_confidence_orders_suspicious_first_and_sinks_none() {
        // 0: 无主体 → 沉底
        let m0 = make_meta("empty", vec![]);
        // 1: 最低未确认 65.0（20.0 已确认应忽略）
        let m1 = make_meta(
            "mid",
            vec![
                subj(Some(20.0), true, RecognitionFailureStage::None),
                subj(Some(65.0), false, RecognitionFailureStage::None),
                subj(Some(88.0), false, RecognitionFailureStage::None),
            ],
        );
        // 2: 全已确认 → 沉底
        let m2 = make_meta(
            "all_verified",
            vec![subj(Some(10.0), true, RecognitionFailureStage::None)],
        );
        // 3: 最低未确认 38.5
        let m3 = make_meta(
            "low",
            vec![subj(Some(38.5), false, RecognitionFailureStage::None)],
        );
        // 4: 存在失败主体（min_unverified_confidence = -1.0）→ 排最前
        let m4 = make_meta(
            "failed",
            vec![
                subj(Some(90.0), false, RecognitionFailureStage::None),
                subj(None, false, RecognitionFailureStage::Classification),
            ],
        );

        let items = vec![m0, m1, m2, m3, m4];
        let criteria = FilterCriteria::default();

        // 升序：失败(4) → 38.5(3) → 65.0(1) → 无主体/全已确认(0, 2 保持原序沉底)
        let asc = apply_filter_and_sort(&items, &criteria, SortBy::LowestConfidence, SortDirection::Ascending);
        assert_eq!(asc, vec![4, 3, 1, 0, 2]);

        // 降序：65.0(1) → 38.5(3) → 失败(4) → 无主体/全已确认(0, 2 仍沉底)
        let desc = apply_filter_and_sort(&items, &criteria, SortBy::LowestConfidence, SortDirection::Descending);
        assert_eq!(desc, vec![1, 3, 4, 0, 2]);
    }

    #[test]
    fn test_sort_options_includes_lowest_confidence() {
        assert_eq!(sort_by_value(SortBy::LowestConfidence), "lowest_confidence");
        assert_eq!(sort_by_from_value("lowest_confidence"), SortBy::LowestConfidence);
        assert!(SORT_OPTIONS.contains(&("lowest_confidence", "最低相似度")));
    }
}
