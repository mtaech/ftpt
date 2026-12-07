//! 群鸟多主体校核纯逻辑（§6.1、§6.3、§6.5）。
//!
//! 职责：
//! - 预览叠加层点选命中测试（小框优先，避免大框遮住重叠小鸟）
//! - 8 色环索引与主题派生取色（仅从 `cx.theme()` 派生，不硬编码刺眼霓虹色）
//! - 单张内同种聚合分组（组内按相似度升序，离群个体排在最前）
//! - 校核队列内主体跳转（跳过已确认主体、支持循环查找）
//! - 裁片像素矩形换算（带观感留白并严格钳制到图界）与按比例适配尺寸计算

use std::cmp::Ordering;
use std::collections::HashMap;

use gpui_kit::Hsla;
use gpui_kit::component::theme::Theme;
use photo_domain::{BBox, RecognitionFailureStage, SubjectSummary};

/// 8 色环长度（§6.1）。
pub const SUBJECT_RING_LEN: usize = 8;

/// 校核裁片默认外扩留白比例（12%，处于 10–15% 观感留白区间）。
pub const CROP_PADDING_RATIO: f32 = 0.12;

/// 裁片在源像素图上的整型矩形（保证 `x + width <= img_w` 且 `y + height <= img_h`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// 单张照片内的同种主体聚合分组（§6.5）。
#[derive(Debug, Clone, PartialEq)]
pub struct SpeciesCluster {
    /// 展示名（与 `SubjectSummary.display_name` 一致）
    pub display_name: String,
    /// 学名（双行对照用；无物种结论时为空串）
    pub latin_name: String,
    /// 该物种下的主体 `index` 列表（按可疑度/相似度升序排列：失败与低分在前，便于先看离群个体）
    pub subject_indices: Vec<u32>,
    /// 该物种主体数量（恒等于 `subject_indices.len()`）
    pub count: usize,
    /// 组内最低相似度（全无相似度时为 `None`）
    pub min_confidence: Option<f32>,
}

/// 预览点击命中测试（§6.1）：在归一化坐标 `(norm_x, norm_y)` 命中的所有主体框里，
/// 按 bbox 面积**升序**选择（小框优先，避免鸟群重叠时小鸟被大框遮死）。
/// 面积相同时按 `subject.index` 升序稳定打破平局；无效/退化框忽略。
pub fn hit_test_subject(subjects: &[SubjectSummary], norm_x: f32, norm_y: f32) -> Option<u32> {
    if !(0.0..=1.0).contains(&norm_x) || !(0.0..=1.0).contains(&norm_y) {
        return None;
    }
    let mut best: Option<(f32, u32)> = None;
    for subj in subjects {
        let b = subj.bbox;
        let w = b.x2 - b.x1;
        let h = b.y2 - b.y1;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        if norm_x >= b.x1 && norm_x <= b.x2 && norm_y >= b.y1 && norm_y <= b.y2 {
            let area = w * h;
            let replace = match best {
                None => true,
                Some((best_area, best_idx)) => {
                    area < best_area
                        || ((area - best_area).abs() <= f32::EPSILON && subj.index < best_idx)
                }
            };
            if replace {
                best = Some((area, subj.index));
            }
        }
    }
    best.map(|(_, idx)| idx)
}

/// 主体序号 → 8 色环槽位索引（`0..8`）。
pub fn subject_ring_color_index(subject_index: u32) -> usize {
    (subject_index as usize) % SUBJECT_RING_LEN
}

/// 主体序号 → 主题派生色（8 色环，仅从 `cx.theme()` 令牌取色，不硬编码霓虹色）。
pub fn subject_ring_color(subject_index: u32, theme: &Theme) -> Hsla {
    match subject_ring_color_index(subject_index) {
        0 => theme.chart_3,
        1 => theme.chart_2,
        2 => theme.chart_1,
        3 => theme.chart_4,
        4 => theme.chart_5,
        5 => theme.info,
        6 => theme.primary,
        _ => theme.success,
    }
}

/// 同种聚合组内排序键：失败主体最先，其次按相似度升序，最后是无相似度的人工手定主体。
fn cluster_member_sort_key(subj: &SubjectSummary) -> (u8, f32, u32) {
    if subj.failure != RecognitionFailureStage::None {
        (0, -1.0, subj.index)
    } else if let Some(conf) = subj.confidence {
        (1, conf, subj.index)
    } else {
        (2, f32::INFINITY, subj.index)
    }
}

/// 单张照片同种聚合（§6.5）：
/// - 按 `display_name` 归组（空名回落 `"<未识别>"`）；
/// - 组内主体按相似度升序排列（离群低分个体排最前，便于肉眼排雷）；
/// - 分组本身按主体数量降序，数量相同时按 `min_confidence` 升序，再按名称字典序稳定排序。
pub fn aggregate_subjects_by_species(subjects: &[SubjectSummary]) -> Vec<SpeciesCluster> {
    let mut grouped: HashMap<String, Vec<&SubjectSummary>> = HashMap::new();
    for subj in subjects {
        let key = if subj.display_name.trim().is_empty() {
            "<未识别>".to_string()
        } else {
            subj.display_name.clone()
        };
        grouped.entry(key).or_default().push(subj);
    }

    let mut clusters: Vec<SpeciesCluster> = grouped
        .into_iter()
        .map(|(display_name, mut members)| {
            members.sort_by(|a, b| {
                let ka = cluster_member_sort_key(a);
                let kb = cluster_member_sort_key(b);
                ka.0.cmp(&kb.0)
                    .then_with(|| ka.1.partial_cmp(&kb.1).unwrap_or(Ordering::Equal))
                    .then_with(|| ka.2.cmp(&kb.2))
            });
            let latin_name = members
                .iter()
                .find_map(|m| (!m.latin_name.trim().is_empty()).then(|| m.latin_name.clone()))
                .unwrap_or_default();
            let min_confidence = members
                .iter()
                .filter_map(|m| m.confidence)
                .fold(None::<f32>, |acc, c| Some(acc.map_or(c, |cur| cur.min(c))));
            let subject_indices: Vec<u32> = members.iter().map(|m| m.index).collect();
            let count = subject_indices.len();
            SpeciesCluster {
                display_name,
                latin_name,
                subject_indices,
                count,
                min_confidence,
            }
        })
        .collect();

    clusters.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| {
                let ca = a.min_confidence.unwrap_or(f32::INFINITY);
                let cb = b.min_confidence.unwrap_or(f32::INFINITY);
                ca.partial_cmp(&cb).unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.display_name.cmp(&b.display_name))
    });

    clusters
}

/// 查找下一只**待复核**主体（跳过 `verified == true` 与无需复核的主体，循环扫描）。
///
/// - `current_index` 为 `Some(idx)` 时，从该主体之后一位开始环形扫完一圈（含回绕到前段）；
/// - `current_index` 为 `None` 或不在列表中时，从列表首位开始找；
/// - 全部已确认或无需复核时返回 `None`。
pub fn next_review_subject(
    subjects: &[SubjectSummary],
    current_index: Option<u32>,
    threshold: f32,
    gap_threshold: f32,
) -> Option<u32> {
    if subjects.is_empty() {
        return None;
    }
    let len = subjects.len();
    let start_offset = current_index
        .and_then(|idx| subjects.iter().position(|s| s.index == idx))
        .map(|pos| (pos + 1) % len)
        .unwrap_or(0);

    for step in 0..len {
        let subj = &subjects[(start_offset + step) % len];
        if subj.needs_review(threshold, gap_threshold) {
            return Some(subj.index);
        }
    }
    None
}

/// 按方向在当前照片的全部主体之间循环切换（`← / →` 键用）。
pub fn adjacent_subject(
    subjects: &[SubjectSummary],
    current_index: Option<u32>,
    delta: isize,
) -> Option<u32> {
    if subjects.is_empty() {
        return None;
    }
    let len = subjects.len() as isize;
    let cur_pos = current_index
        .and_then(|idx| subjects.iter().position(|s| s.index == idx))
        .map(|p| p as isize);
    let next_pos = match cur_pos {
        Some(pos) => (pos + delta).rem_euclid(len) as usize,
        None => {
            if delta < 0 {
                subjects.len() - 1
            } else {
                0
            }
        }
    };
    Some(subjects[next_pos].index)
}

/// 归一化 `bbox` → 源图像素裁片矩形（带 `padding_ratio` 上下文留白并严格钳制到图界）。
///
/// - `padding_ratio` 钳制在 `0.0..=0.5`（默认使用 [`CROP_PADDING_RATIO`] = 0.12）；
/// - 图宽高为 0 或归一化框退化（`x2 <= x1` / `y2 <= y1`）返回 `None`；
/// - 保证返回矩形 `width >= 1 && height >= 1 && x + width <= img_w && y + height <= img_h`。
pub fn crop_pixel_rect(
    bbox: BBox,
    img_w: u32,
    img_h: u32,
    padding_ratio: f32,
) -> Option<PixelRect> {
    if img_w == 0 || img_h == 0 {
        return None;
    }
    let x1 = bbox.x1.clamp(0.0, 1.0);
    let y1 = bbox.y1.clamp(0.0, 1.0);
    let x2 = bbox.x2.clamp(0.0, 1.0);
    let y2 = bbox.y2.clamp(0.0, 1.0);
    let bw = x2 - x1;
    let bh = y2 - y1;
    if bw <= 0.0 || bh <= 0.0 {
        return None;
    }

    let pad = padding_ratio.clamp(0.0, 0.5);
    let pad_x = bw * pad;
    let pad_y = bh * pad;
    let nx1 = (x1 - pad_x).clamp(0.0, 1.0);
    let ny1 = (y1 - pad_y).clamp(0.0, 1.0);
    let nx2 = (x2 + pad_x).clamp(0.0, 1.0);
    let ny2 = (y2 + pad_y).clamp(0.0, 1.0);

    let x = (nx1 * img_w as f32).floor().clamp(0.0, (img_w - 1) as f32) as u32;
    let y = (ny1 * img_h as f32).floor().clamp(0.0, (img_h - 1) as f32) as u32;
    let x2_px = (nx2 * img_w as f32)
        .ceil()
        .clamp((x + 1) as f32, img_w as f32) as u32;
    let y2_px = (ny2 * img_h as f32)
        .ceil()
        .clamp((y + 1) as f32, img_h as f32) as u32;

    Some(PixelRect {
        x,
        y,
        width: (x2_px - x).max(1),
        height: (y2_px - y).max(1),
    })
}

/// 按原图宽高比把裁片适配到 `(max_w, max_h)` 盒内（避免 gpui `img()` 撑变形或被裁切）。
pub fn fit_crop_box(max_w: f32, max_h: f32, img_w: u32, img_h: u32) -> (f32, f32) {
    let w = img_w.max(1) as f32;
    let h = img_h.max(1) as f32;
    let mw = max_w.max(1.0);
    let mh = max_h.max(1.0);
    let scale = (mw / w).min(mh / h);
    ((w * scale).max(1.0), (h * scale).max(1.0))
}

/// 右栏单主体校核裁片容器的最大适配盒 `(max_w, max_h)`（随右栏宽 `panel_width` 响应式计算）。
///
/// 宽度 `(panel_width - 36.0).clamp(180.0, 444.0)`、高度恒定 `140.0`；
/// 保证 240–480px 全宽下裁片零横向裁切且宽栏自然放大，非有限 `NaN` 宽度回落最小安全宽。
pub fn single_crop_max_box(panel_width: f32) -> (f32, f32) {
    let w = if panel_width.is_nan() {
        180.0
    } else {
        (panel_width - 36.0).clamp(180.0, 444.0)
    };
    (w, 140.0)
}

/// 右栏同种聚合墙（2 列）单格裁片的最大适配盒 `(max_w, max_h)`（随右栏宽 `panel_width` 响应式计算）。
///
/// 宽度 `((panel_width - 34.0) / 2.0 - 10.0).clamp(84.0, 210.0)`、高度恒定 `76.0`；
/// 保证 240–480px 下双列不越界、不横向裁切，非有限 `NaN` 宽度回落最小安全宽。
pub fn cluster_crop_max_box(panel_width: f32) -> (f32, f32) {
    let w = if panel_width.is_nan() {
        84.0
    } else {
        ((panel_width - 34.0) / 2.0 - 10.0).clamp(84.0, 210.0)
    };
    (w, 76.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::SubjectSource;

    fn mk_subject(
        index: u32,
        name: &str,
        latin: &str,
        confidence: Option<f32>,
        bbox: BBox,
        verified: bool,
        failure: RecognitionFailureStage,
    ) -> SubjectSummary {
        SubjectSummary {
            index,
            display_name: name.to_string(),
            latin_name: latin.to_string(),
            confidence,
            bbox,
            source: SubjectSource::Auto,
            verified,
            failure,
            gap_to_runner_up: Some(10.0),
            candidates: Vec::new(),
        }
    }

    #[test]
    fn test_hit_test_subject_prefers_smaller_bbox() {
        let big = mk_subject(
            0,
            "白鹭",
            "Egretta garzetta",
            Some(80.0),
            BBox {
                x1: 0.1,
                y1: 0.1,
                x2: 0.9,
                y2: 0.9,
            },
            false,
            RecognitionFailureStage::None,
        );
        let small = mk_subject(
            1,
            "夜鹭",
            "Nycticorax nycticorax",
            Some(55.0),
            BBox {
                x1: 0.3,
                y1: 0.3,
                x2: 0.5,
                y2: 0.5,
            },
            false,
            RecognitionFailureStage::None,
        );
        let subjects = vec![big, small];

        // 重叠区域必须优先命中面积更小的框
        assert_eq!(hit_test_subject(&subjects, 0.4, 0.4), Some(1));
        // 仅在大框内时命中大框
        assert_eq!(hit_test_subject(&subjects, 0.15, 0.15), Some(0));
        // 框外或越界返回 None
        assert_eq!(hit_test_subject(&subjects, 0.05, 0.05), None);
        assert_eq!(hit_test_subject(&subjects, -0.1, 0.5), None);
        assert_eq!(hit_test_subject(&subjects, 1.2, 0.5), None);
    }

    #[test]
    fn test_hit_test_subject_ignores_degenerate_and_breaks_ties_by_index() {
        let degenerate = mk_subject(
            0,
            "无效",
            "",
            None,
            BBox {
                x1: 0.5,
                y1: 0.5,
                x2: 0.5,
                y2: 0.8,
            },
            false,
            RecognitionFailureStage::None,
        );
        let box_b = mk_subject(
            2,
            "白鹭",
            "",
            Some(70.0),
            BBox {
                x1: 0.2,
                y1: 0.2,
                x2: 0.6,
                y2: 0.6,
            },
            false,
            RecognitionFailureStage::None,
        );
        let box_a = mk_subject(
            1,
            "苍鹭",
            "",
            Some(70.0),
            BBox {
                x1: 0.2,
                y1: 0.2,
                x2: 0.6,
                y2: 0.6,
            },
            false,
            RecognitionFailureStage::None,
        );
        assert_eq!(hit_test_subject(&[degenerate, box_b, box_a], 0.4, 0.4), Some(1));
    }

    #[test]
    fn test_subject_ring_color_index_wraps_mod_8() {
        for i in 0..24u32 {
            assert_eq!(subject_ring_color_index(i), (i as usize) % 8);
        }
    }

    #[test]
    fn test_aggregate_subjects_by_species_sorts_outliers_first() {
        let subjects = vec![
            mk_subject(
                0,
                "白鹭",
                "Egretta garzetta",
                Some(88.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                1,
                "苍鹭",
                "Ardea cinerea",
                Some(76.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                2,
                "白鹭",
                "Egretta garzetta",
                Some(42.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                3,
                "白鹭",
                "Egretta garzetta",
                None,
                BBox::full(),
                true,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                4,
                "白鹭",
                "Egretta garzetta",
                Some(65.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
        ];

        let clusters = aggregate_subjects_by_species(&subjects);
        assert_eq!(clusters.len(), 2);
        // 数量多的白鹭排第 1
        assert_eq!(clusters[0].display_name, "白鹭");
        assert_eq!(clusters[0].latin_name, "Egretta garzetta");
        assert_eq!(clusters[0].count, 4);
        assert_eq!(clusters[0].min_confidence, Some(42.0));
        // 组内按相似度升序：42.0 -> 65.0 -> 88.0 -> 手定无相似度(None)
        assert_eq!(clusters[0].subject_indices, vec![2, 4, 0, 3]);

        assert_eq!(clusters[1].display_name, "苍鹭");
        assert_eq!(clusters[1].count, 1);
        assert_eq!(clusters[1].subject_indices, vec![1]);
    }

    #[test]
    fn test_next_review_subject_skips_verified_and_wraps() {
        let subjects = vec![
            mk_subject(
                0,
                "白鹭",
                "",
                Some(40.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                1,
                "白鹭",
                "",
                Some(35.0),
                BBox::full(),
                true, // 已确认，应跳过
                RecognitionFailureStage::None,
            ),
            mk_subject(
                2,
                "苍鹭",
                "",
                Some(85.0), // 高于阈值且间隔足够，无需复核
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                3,
                "夜鹭",
                "",
                Some(45.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
        ];

        assert_eq!(next_review_subject(&subjects, None, 50.0, 3.0), Some(0));
        assert_eq!(next_review_subject(&subjects, Some(0), 50.0, 3.0), Some(3));
        // 从 3 往后循环回绕到 0
        assert_eq!(next_review_subject(&subjects, Some(3), 50.0, 3.0), Some(0));

        // 全部已确认时返回 None
        let mut all_verified = subjects;
        for s in &mut all_verified {
            s.verified = true;
        }
        assert_eq!(next_review_subject(&all_verified, Some(0), 50.0, 3.0), None);
    }

    #[test]
    fn test_adjacent_subject_wraps_both_directions() {
        let subjects = vec![
            mk_subject(
                0,
                "A",
                "",
                Some(80.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                1,
                "B",
                "",
                Some(80.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
            mk_subject(
                2,
                "C",
                "",
                Some(80.0),
                BBox::full(),
                false,
                RecognitionFailureStage::None,
            ),
        ];
        assert_eq!(adjacent_subject(&subjects, None, 1), Some(0));
        assert_eq!(adjacent_subject(&subjects, None, -1), Some(2));
        assert_eq!(adjacent_subject(&subjects, Some(0), -1), Some(2));
        assert_eq!(adjacent_subject(&subjects, Some(2), 1), Some(0));
        assert_eq!(adjacent_subject(&[], Some(0), 1), None);
    }

    #[test]
    fn test_crop_pixel_rect_padding_and_clamp() {
        // 居中框：外扩 12%
        let rect = crop_pixel_rect(
            BBox {
                x1: 0.25,
                y1: 0.25,
                x2: 0.75,
                y2: 0.75,
            },
            1000,
            800,
            CROP_PADDING_RATIO,
        )
        .unwrap();
        // bw = 0.5 -> pad_x = 0.06 -> [0.19, 0.81] => x=190, x2=810, w=620
        assert_eq!(rect.x, 190);
        assert_eq!(rect.width, 620);
        assert_eq!(rect.y, 152);
        assert_eq!(rect.height, 496);
        assert!(rect.x + rect.width <= 1000);
        assert!(rect.y + rect.height <= 800);

        // 贴边框：必须严格钳制到 [0, img_w] × [0, img_h]
        let edge = crop_pixel_rect(
            BBox {
                x1: 0.0,
                y1: 0.9,
                x2: 0.1,
                y2: 1.0,
            },
            100,
            100,
            0.15,
        )
        .unwrap();
        assert_eq!(edge.x, 0);
        assert!(edge.x + edge.width <= 100);
        assert!(edge.y + edge.height <= 100);
        assert!(edge.width >= 1 && edge.height >= 1);

        // 非法尺寸 / 退化框返回 None
        assert_eq!(crop_pixel_rect(BBox::full(), 0, 100, 0.12), None);
        assert_eq!(
            crop_pixel_rect(
                BBox {
                    x1: 0.5,
                    y1: 0.2,
                    x2: 0.5,
                    y2: 0.8
                },
                100,
                100,
                0.12
            ),
            None
        );
    }

    #[test]
    fn test_fit_crop_box_preserves_aspect_inside_bounds() {
        let (w, h) = fit_crop_box(220.0, 148.0, 400, 200);
        assert!(w <= 220.01 && h <= 148.01);
        assert!((w / h - 2.0).abs() < 0.01);

        let (w2, h2) = fit_crop_box(220.0, 148.0, 200, 400);
        assert!(w2 <= 220.01 && h2 <= 148.01);
        assert!((w2 / h2 - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_single_and_cluster_crop_max_box_key_widths_monotonic_and_bounded() {
        // 关键档位精确值：240 / 268 / 480
        assert_eq!(single_crop_max_box(240.0), (204.0, 140.0));
        assert_eq!(single_crop_max_box(268.0), (232.0, 140.0));
        assert_eq!(single_crop_max_box(480.0), (444.0, 140.0));

        assert_eq!(cluster_crop_max_box(240.0), (93.0, 76.0));
        assert_eq!(cluster_crop_max_box(268.0), (107.0, 76.0));
        assert_eq!(cluster_crop_max_box(480.0), (210.0, 76.0));

        // 极端宽度与非有限值：严格钳制在上下界内
        for low in [f32::NEG_INFINITY, -500.0, 0.0, 120.0, 200.0, f32::NAN] {
            assert_eq!(single_crop_max_box(low), (180.0, 140.0), "low={low}");
            assert_eq!(cluster_crop_max_box(low), (84.0, 76.0), "low={low}");
        }
        for high in [480.0, 600.0, 2000.0, f32::INFINITY] {
            assert_eq!(single_crop_max_box(high), (444.0, 140.0), "high={high}");
            assert_eq!(cluster_crop_max_box(high), (210.0, 76.0), "high={high}");
        }

        // 单调非递减 + 在 240..=480 有效区间内绝不超出面板可用宽度
        let samples = [0.0_f32, 160.0, 200.0, 240.0, 268.0, 320.0, 400.0, 480.0, 800.0];
        let mut prev_single = 0.0_f32;
        let mut prev_cluster = 0.0_f32;
        for pw in samples {
            let (sw, sh) = single_crop_max_box(pw);
            let (cw, ch) = cluster_crop_max_box(pw);
            assert_eq!(sh, 140.0);
            assert_eq!(ch, 76.0);
            assert!((180.0..=444.0).contains(&sw));
            assert!((84.0..=210.0).contains(&cw));
            assert!(sw >= prev_single, "single_crop_max_box 非单调: pw={pw}");
            assert!(cw >= prev_cluster, "cluster_crop_max_box 非单调: pw={pw}");
            if (240.0..=480.0).contains(&pw) {
                assert!(sw + 36.0 <= pw + f32::EPSILON, "单裁片越界: pw={pw}, sw={sw}");
                assert!(
                    2.0 * (cw + 10.0) + 34.0 <= pw + f32::EPSILON,
                    "聚合双列裁片越界: pw={pw}, cw={cw}"
                );
            }
            prev_single = sw;
            prev_cluster = cw;
        }
        // 三档典型宽严格递增
        assert!(single_crop_max_box(240.0).0 < single_crop_max_box(268.0).0);
        assert!(single_crop_max_box(268.0).0 < single_crop_max_box(480.0).0);
        assert!(cluster_crop_max_box(240.0).0 < cluster_crop_max_box(268.0).0);
        assert!(cluster_crop_max_box(268.0).0 < cluster_crop_max_box(480.0).0);
    }
}
