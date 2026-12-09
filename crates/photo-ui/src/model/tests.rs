//! Appendix B 纯函数单元测试套件。

use chrono::NaiveDate;
use photo_domain::{
    CaptureMeta, ColorLabel, ImageFormat, Rating, RecognitionFilter, RecognitionStatus, SortBy,
    SubjectSummary,
};
use photo_engine::template::{NameTemplateContext, render_name_template};

use super::*;

fn make_meta(base_name: &str, primary_path: &str, primary_format: &str) -> CaptureMeta {
    CaptureMeta {
        index: 0,
        base_name: base_name.to_string(),
        primary_path: primary_path.to_string(),
        primary_format: primary_format.to_string(),
        file_size: Some(1024),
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
        keywords: vec![],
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
    }
}

#[test]
fn test_lens_options_dedup_sorted_and_skips_blank() {
    let mut a = make_meta("a", "/p/a.jpg", "JPEG");
    a.lens = Some("RF24-70mm F2.8".to_string());
    let mut b = make_meta("b", "/p/b.jpg", "JPEG");
    b.lens = Some(" RF24-70mm F2.8 ".to_string()); // 前后空白归一后与 a 相同
    let mut c = make_meta("c", "/p/c.jpg", "JPEG");
    c.lens = Some("".to_string()); // 空串不进候选
    let d = make_meta("d", "/p/d.jpg", "JPEG"); // None 不进候选
    let mut e = make_meta("e", "/p/e.jpg", "JPEG");
    e.lens = Some("EF100-400mm".to_string());

    assert_eq!(
        lens_options(&[a, b, c, d, e]),
        vec!["EF100-400mm".to_string(), "RF24-70mm F2.8".to_string()]
    );
}

#[test]
fn test_taxon_options_include_subjects_and_skip_unrecognized() {
    let mut a = make_meta("a", "/p/a.jpg", "JPEG");
    a.taxon_name = Some("大山雀".to_string());
    a.subjects = vec![
        photo_domain::SubjectSummary {
            display_name: "大山雀".to_string(),
            confidence: Some(70.0),
            ..Default::default()
        },
        photo_domain::SubjectSummary {
            index: 1,
            display_name: "远东山雀".to_string(),
            confidence: Some(55.0),
            ..Default::default()
        },
    ];
    let mut b = make_meta("b", "/p/b.jpg", "JPEG");
    // 主体识别失败时占位名不进候选（选了也永远筛不到东西）
    b.subjects = vec![photo_domain::SubjectSummary {
        display_name: "<未识别>".to_string(),
        confidence: None,
        ..Default::default()
    }];

    // 去重 + 按码位排序：大 (e5…) < 远 (e8…)
    assert_eq!(
        taxon_options(&[a, b]),
        vec!["大山雀".to_string(), "远东山雀".to_string()]
    );
}

#[test]
fn test_filter_captures_date_taken_null_excluded_when_range_set() {
    let mut criteria = FilterCriteria::default();
    criteria.date_from = Some(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());

    let m1 = make_meta("a", "/photos/a.jpg", "JPEG"); // date_taken is None
    let indices = filter_captures(&[m1], &criteria);
    assert!(indices.is_empty(), "dateTaken=null 应被排除");
}

#[test]
fn test_filter_captures_date_taken_unparseable_kept() {
    let mut criteria = FilterCriteria::default();
    criteria.date_from = Some(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());

    let mut m1 = make_meta("a", "/photos/a.jpg", "JPEG");
    m1.date_taken = Some("not-a-valid-date".to_string());

    let indices = filter_captures(&[m1], &criteria);
    assert_eq!(indices, vec![0], "dateTaken 解析失败应保留");
}

#[test]
fn test_filter_captures_taxon_any_subject_match() {
    // 主主体是乌鸫，但筛选「大山雀」——多主体任一命中即保留
    let mut m = make_meta("a", "/photos/a.jpg", "JPEG");
    m.taxon_name = Some("乌鸫".to_string());
    m.subjects = vec![
        SubjectSummary { display_name: "乌鸫".to_string(), confidence: Some(88.0), ..Default::default() },
        SubjectSummary { index: 1, display_name: "大山雀".to_string(), confidence: Some(77.0), ..Default::default() },
    ];
    let mut criteria = FilterCriteria::default();
    criteria.taxon_names = vec!["大山雀".to_string()];
    assert_eq!(filter_captures(&[m.clone()], &criteria), vec![0]);

    // 未命中的物种 → 排除
    criteria.taxon_names = vec!["翠鸟".to_string()];
    assert!(filter_captures(&[m], &criteria).is_empty());
}

#[test]
fn test_filter_captures_taxon_single_subject_fallback() {
    // 旧数据（subjects 空）：退化到主主体 taxon_name 匹配
    let mut m = make_meta("a", "/photos/a.jpg", "JPEG");
    m.taxon_name = Some("乌鸫".to_string());
    let mut criteria = FilterCriteria::default();
    criteria.taxon_names = vec!["乌鸫".to_string()];
    assert_eq!(filter_captures(&[m], &criteria), vec![0]);
}

#[test]
fn test_filter_captures_raw_wildcard() {
    let mut criteria = FilterCriteria::default();
    criteria.format_filter = Some(ImageFormat::Raw("RAW".to_string()));

    let m1 = make_meta("a", "/photos/a.nef", "NEF");
    let m2 = make_meta("b", "/photos/b.jpg", "JPEG");
    let indices = filter_captures(&[m1, m2], &criteria);
    assert_eq!(indices, vec![0], "RAW 通配应匹配 NEF，不匹配 JPEG");
}

#[test]
fn test_filter_captures_min_rating() {
    let mut criteria = FilterCriteria::default();
    criteria.min_rating = Some(Rating::Three);

    let mut m1 = make_meta("a", "/photos/a.jpg", "JPEG");
    m1.rating = Rating::None;
    let mut m2 = make_meta("b", "/photos/b.jpg", "JPEG");
    m2.rating = Rating::Two;
    let mut m3 = make_meta("c", "/photos/c.jpg", "JPEG");
    m3.rating = Rating::Three;
    let mut m4 = make_meta("d", "/photos/d.jpg", "JPEG");
    m4.rating = Rating::Five;

    let indices = filter_captures(&[m1, m2, m3, m4], &criteria);
    assert_eq!(indices, vec![2, 3], "minRating=Three 应排除 None/1/2 星");
}

#[test]
fn test_filter_captures_recognition_filter_not_recognized() {
    let mut criteria = FilterCriteria::default();
    criteria.recognition_filter = RecognitionFilter::NotRecognized;

    let mut m1 = make_meta("a", "/photos/a.jpg", "JPEG");
    m1.recognition_status = None;
    let mut m2 = make_meta("b", "/photos/b.jpg", "JPEG");
    m2.recognition_status = Some(RecognitionStatus::Confirmed);
    let mut m3 = make_meta("c", "/photos/c.jpg", "JPEG");
    m3.recognition_status = Some(RecognitionStatus::Unrecognized);

    let indices = filter_captures(&[m1, m2, m3], &criteria);
    assert_eq!(
        indices,
        vec![0],
        "NotRecognized 只留 recognition_status == None"
    );
}

#[test]
fn test_has_active_filters() {
    let default_c = FilterCriteria::default();
    assert!(!has_active_filters(&default_c), "全默认应为 false");

    let mut c1 = FilterCriteria::default();
    c1.min_rating = Some(Rating::One);
    assert!(has_active_filters(&c1));

    let mut c2 = FilterCriteria::default();
    c2.unflagged_filter = true;
    assert!(has_active_filters(&c2));
}

#[test]
fn test_empty_source_only_filters_zero_byte_files() {
    let mut criteria = FilterCriteria::default();
    criteria.empty_source_only = true;
    assert!(
        has_active_filters(&criteria),
        "只看空文件也算筛选生效（批量操作安全边界要靠它）"
    );

    let mut broken = make_meta("broken", "/x/broken.RW2", "RW2");
    broken.file_size = Some(0);
    let mut broken_unknown = make_meta("unknown", "/x/unknown.RW2", "RW2");
    broken_unknown.file_size = None;
    let ok = make_meta("ok", "/x/ok.jpg", "JPEG");

    let items = vec![broken, broken_unknown, ok];
    assert_eq!(
        filter_captures(&items, &criteria),
        vec![0],
        "只留 0 字节那张；大小未知的不冤判"
    );
}

#[test]
fn test_group_stacks_cross_directory_and_scattered() {
    let m1 = make_meta("DSC_001", "/dir1/DSC_001.jpg", "JPEG");
    let m2 = make_meta("DSC_002", "/dir1/DSC_002.jpg", "JPEG");
    let m3 = make_meta("DSC_001", "/dir2/DSC_001.jpg", "JPEG");
    let m4 = make_meta("DSC_001", "/dir1/DSC_001.nef", "NEF");

    let items = vec![m1, m2, m3, m4];
    let groups = group_stacks(&[0, 1, 2, 3], &items);

    // /dir1 的 DSC_001 应聚合成一组 (含 0 和 3)
    // /dir2 的 DSC_001 应为独立组 (含 2)
    assert_eq!(groups.len(), 3);
    let g_dir1_001 = groups.iter().find(|g| g.members.contains(&0)).unwrap();
    assert_eq!(g_dir1_001.members, vec![0, 3]);
    assert_eq!(g_dir1_001.active, 0); // jpg 优先于 nef
    assert!(g_dir1_001.key.contains("DSC_001"));
}

#[test]
fn test_group_by_time_gap_boundaries() {
    let mut m1 = make_meta("1", "/1.jpg", "JPEG");
    m1.date_taken = Some("2026-01-01T12:00:00".to_string());
    let mut m2 = make_meta("2", "/2.jpg", "JPEG");
    m2.date_taken = Some("2026-01-01T12:00:02".to_string()); // +2000ms
    let mut m3 = make_meta("3", "/3.jpg", "JPEG");
    m3.date_taken = Some("2026-01-01T12:00:05".to_string()); // +3000ms
    let m4 = make_meta("4", "/4.jpg", "JPEG"); // no date

    let items = vec![m1, m2, m3, m4];
    let groups = group_by_time(&[0, 1, 2, 3], &items, STACK_TIME_GAP_MS);

    // 0 和 1 相差 2000ms -> 同组
    // 2 与 1 相差 3000ms -> 新组
    // 3 无时间 -> 独立组 x-3
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0].members, vec![0, 1]);
    assert_eq!(groups[1].members, vec![2]);
    assert_eq!(groups[2].members, vec![3]);
    assert_eq!(groups[2].key, "x-3");
}

#[test]
fn test_pick_primary_jpeg_over_raw() {
    let m1 = make_meta("a", "/a.nef", "NEF");
    let m2 = make_meta("a", "/a.jpg", "JPEG");
    let items = vec![m1, m2];
    assert_eq!(pick_primary(&[0, 1], &items), 1);

    // 纯 RAW 选组内首个
    let m3 = make_meta("b", "/b.cr3", "CR3");
    let m4 = make_meta("b", "/b.nef", "NEF");
    let items2 = vec![m3, m4];
    assert_eq!(pick_primary(&[0, 1], &items2), 0);
}

#[test]
fn test_compute_burst_groups() {
    let mut m1 = make_meta("1", "/1.jpg", "JPEG");
    m1.date_taken = Some("2026:06:28 10:15:30".to_string());
    let mut m2 = make_meta("2", "/2.jpg", "JPEG");
    m2.date_taken = Some("2026:06:28 10:15:31".to_string());
    let mut m3 = make_meta("3", "/3.jpg", "JPEG");
    m3.date_taken = Some("2026:06:28 10:15:40".to_string()); // 独立单张

    let items = vec![m1, m2, m3];
    let map = compute_burst_groups(&items, 2000);
    assert_eq!(map.len(), 2, "只有 size>=2 的组被登记");
    assert_eq!(map.get(&0).unwrap().size, 2);
    assert_eq!(map.get(&1).unwrap().size, 2);
    assert!(!map.contains_key(&2), "单张不登记");

    // 越界时间 (13月) -> 视为 null
    assert!(parse_exif_date(Some("2026:13:28 10:15:30")).is_none());
}

#[test]
fn test_pick_best_frame_deterministic() {
    let mut m1 = make_meta("1", "/photos/b.jpg", "JPEG");
    m1.file_size = Some(5000);

    let mut m2 = make_meta("2", "/photos/a.jpg", "JPEG");
    m2.file_size = Some(5000);

    let items = vec![m1, m2];
    let best = pick_best_frame(&items).unwrap();
    assert_eq!(best, "/photos/a.jpg", "尺寸并列时路径升序决定");
}

/// 预览图源选择：显示尺寸超过母版像素就要换真原图（否则 1:1 只是放大 2560 母版）。
#[test]
fn test_exceeds_master_res_boundary() {
    // 适应窗口（44MP RAW 在 ~850px 视口里 ≈ 812px）不触发
    assert!(!exceeds_master_res((812.0, 541.0), 2560));
    // 正好等于母版长边不触发（1 像素之内不折腾）
    assert!(!exceeds_master_res((2560.0, 1707.0), 2560));
    assert!(exceeds_master_res((2560.5, 1707.0), 2560));
    // 1:1：显示尺寸 = EXIF 自然尺寸
    assert!(exceeds_master_res((8152.0, 5432.0), 2560));
    // 竖幅按长边判断
    assert!(exceeds_master_res((1707.0, 4000.0), 2560));
}

/// 常规图的显示源：**显示像素**超过母版就切原文件——不再只认「1:1 哨兵」。
///
/// 回归用户报的「JPG 的解码不是全分辨率」：滚轮是连续缩放，几乎不可能精确落进
/// 哨兵（preview_zoom == 0.0），旧实现在 2560 之后到 100% 之间一直放大母版（糊）。
#[test]
fn test_wants_original_switches_on_display_pixels_only() {
    let master = 2560;
    // 适应窗口（44MP JPEG 在 ~850px 视口里 ≈ 812px）不切：母版够用
    assert!(!wants_original(false, (812.0, 541.0), master, true, false, false));
    // 正好等于母版长边不切（1 像素之内不折腾），超一点就切
    assert!(!wants_original(false, (2560.0, 1707.0), master, true, false, false));
    assert!(wants_original(false, (2560.5, 1707.0), master, true, false, false));
    // 「放大到 120%」这种中间档位也要切（旧实现不切 → 用户看到的糊）
    assert!(wants_original(false, (3300.0, 2200.0), master, true, false, false));
    // 1:1 哨兵：即使原图不大（显示 1600 < 母版 2560）也给真原文件（母版是重编码件）
    assert!(wants_original(false, (1600.0, 1200.0), master, true, false, true));
    // 原文件不在盘上（失踪文件）不能切
    assert!(!wants_original(false, (8152.0, 5432.0), master, false, false, true));
    // 调整态不切原文件（原文件没有烘焙参数，切过去会静默丢调整效果）
    assert!(!wants_original(false, (8152.0, 5432.0), master, true, true, true));
    // RAW 不走这条（渲染层解不了 RAW，走 wants_raw_full）
    assert!(!wants_original(true, (8152.0, 5432.0), master, true, false, true));
}

/// RAW 的全分辨率母版判据：只有 RAW、超过母版、且不在调整态
#[test]
fn test_wants_raw_full_only_for_raw_over_master() {
    let master = 2560;
    assert!(wants_raw_full(true, (8152.0, 5432.0), master, false));
    assert!(!wants_raw_full(true, (812.0, 541.0), master, false));
    assert!(!wants_raw_full(true, (8152.0, 5432.0), master, true));
    assert!(!wants_raw_full(false, (8152.0, 5432.0), master, false));
}

#[test]
fn test_preview_math() {
    assert_eq!(clamp_pan_axis(500.0, 600.0, 10.0), 0.0); // disp <= container -> 0
    assert_eq!(fit_scale(800.0, 600.0, 400.0, 300.0), 1.0); // 小图不放大

    // 缩放后光标下的点保持不动
    let old_disp = (800.0, 600.0);
    let new_disp = (1000.0, 750.0);
    let container = (1200.0, 900.0);
    let pan = (50.0, -30.0);
    let cursor = (600.0, 450.0);
    let new_pan = pan_after_cursor_zoom(old_disp, new_disp, container, pan, cursor);

    // 检验缩放前后的光标图像相对点
    let old_origin_x = preview_center_offset(old_disp.0, container.0) + pan.0;
    let old_img_pt_x = (cursor.0 - old_origin_x) / old_disp.0;

    let new_origin_x = preview_center_offset(new_disp.0, container.0) + new_pan.0;
    let new_img_pt_x = (cursor.0 - new_origin_x) / new_disp.0;

    assert!((old_img_pt_x - new_img_pt_x).abs() < 1e-6);
}


/// 滚轮滚动：只有溢出视口时才滚，否则交回缩放（用户报「单张视图下不能用滚轮滚动图片」）。
#[test]
fn test_wheel_scroll_only_when_content_overflows() {
    let container = (400.0, 300.0);
    // 图片完整可见：没有可滚动的方向 → None（调用方回退成缩放，滚轮不该是死的）
    assert_eq!(wheel_scroll_pan((200.0, 150.0), container, (0.0, 0.0), (0.0, 50.0), false), None);
    // 纵向溢出：滚轮向下（delta.y > 0）→ 看到图片下方，pan 变小
    let panned = wheel_scroll_pan((400.0, 900.0), container, (0.0, 0.0), (0.0, 50.0), false).unwrap();
    assert_eq!(panned.0, 0.0);
    assert!(panned.1 < 0.0, "向下滚应露出图片下半部分：{panned:?}");
    // 横向不溢出时，触控板横向分量无效（没得滚）
    assert_eq!(wheel_scroll_pan((200.0, 900.0), container, (0.0, 0.0), (30.0, 0.0), false), None);
}

#[test]
fn test_wheel_scroll_shift_prefers_horizontal_and_falls_back() {
    let container = (400.0, 300.0);
    // 横向溢出：Shift + 纵向滚轮 → 横向滚动
    let panned = wheel_scroll_pan((900.0, 200.0), container, (0.0, 0.0), (0.0, 50.0), true).unwrap();
    assert!(panned.0 < 0.0 && panned.1 == 0.0, "{panned:?}");
    // 横向不溢出但纵向溢出：Shift 仍回落成纵向滚动，而不是什么都不做
    let panned = wheel_scroll_pan((200.0, 900.0), container, (0.0, 0.0), (0.0, 50.0), true).unwrap();
    assert!(panned.1 < 0.0 && panned.0 == 0.0, "{panned:?}");
    // 触控板横向分量不需要 Shift
    let panned = wheel_scroll_pan((900.0, 200.0), container, (0.0, 0.0), (-30.0, 0.0), false).unwrap();
    assert!(panned.0 > 0.0, "{panned:?}");
}

#[test]
fn test_wheel_scroll_clamps_to_image_edges() {
    let container = (400.0, 300.0);
    let first = wheel_scroll_pan((900.0, 200.0), container, (0.0, 0.0), (0.0, 10_000.0), true).unwrap();
    // 到边界后再滚不再越界（图片边缘不会被拉进视口内）
    let again = wheel_scroll_pan((900.0, 200.0), container, first, (0.0, 10_000.0), true).unwrap();
    assert_eq!(first, again);
    // 900 宽的图在 400 宽的视口里：左边缘最多推到 -(900-400)/2 = -250
    assert_eq!(first.0, -250.0);
}
/// 1:1 是**哨兵值**：真实倍率是 `1 / fit`，不是 1。旧口径按 1.0 算，于是「在 1:1 按 +」
/// 落到 `fit × 1.25`（大图比 1:1 小一大截，图反而缩了）——「放大缩小不舒畅」的元凶之一。
#[test]
fn test_effective_zoom_treats_one_to_one_as_one_over_fit() {
    let fit = 0.4;
    assert_eq!(effective_zoom(0.0, fit), 2.5); // 1:1
    assert_eq!(effective_zoom(1.0, fit), 1.0); // 适应窗口
    assert_eq!(effective_zoom(2.0, fit), 2.0); // fit × 2
    // 从 1:1 放大一步：绝对尺寸 = 原图 1.25 倍（旧口径是 fit×1.25 = 0.5）
    let zoomed = zoom_step(0.0, fit, 1.25);
    assert!((fit * effective_zoom(zoomed, fit) - 1.25).abs() < 1e-9);
    // 从 1:1 缩回「适应窗口」：正好落在哨兵 1.0 上
    assert_eq!(zoom_step(0.0, fit, 1.0 / 2.5), 1.0);
    // 再缩到下限也不越界
    assert!(effective_zoom(zoom_step(0.0, fit, 1e-6), fit) >= ZOOM_MIN - 1e-9);
    // 超大原图（fit=0.05 → 1:1 就是 20 倍）：从 1:1 按 + 至少不能反而缩水
    let huge = zoom_step(0.0, 0.05, 1.25);
    assert!(0.05 * effective_zoom(huge, 0.05) >= 1.0 - 1e-9);
    // 缩放上限不把 1:1 封在外面
    assert!(zoom_bounds(0.05).1 >= 20.0);
}

/// 滚轮：一格（150px）正好一档，触控板的小增量连续折算（不是固定 25% 的硬跳）。
#[test]
fn test_wheel_zoom_factor_is_continuous() {
    assert!((wheel_zoom_factor(0.0) - 1.0).abs() < 1e-12);
    assert!((wheel_zoom_factor(WHEEL_NOTCH_PX) - WHEEL_ZOOM_PER_NOTCH).abs() < 1e-12);
    assert!((wheel_zoom_factor(-WHEEL_NOTCH_PX) - 1.0 / WHEEL_ZOOM_PER_NOTCH).abs() < 1e-12);
    // 触控板一帧 30px ≈ +3.7%
    let fine = wheel_zoom_factor(30.0);
    assert!(fine > 1.0 && fine < 1.05, "{fine}");
    // 两小步 = 一大步（指数映射可累加）
    let two = wheel_zoom_factor(75.0) * wheel_zoom_factor(75.0);
    assert!((two - WHEEL_ZOOM_PER_NOTCH).abs() < 1e-9);
}

/// 滚轮以光标为锚点：光标下的那个图像点在缩放前后不动（图片溢出视口时）。
#[test]
fn test_cursor_zoom_anchors_on_cursor_and_clamps() {
    let fit = 0.5;
    let disp = (2400.0, 1800.0);
    let container = (1200.0, 900.0);
    let pan = (0.0, 0.0);
    let cursor = (200.0, 700.0); // 视口左下附近，刻意不是中心
    let (zoom, new_pan) = cursor_zoom(1.0, fit, disp, container, pan, cursor, 1.2).unwrap();
    assert!((zoom - 1.2).abs() < 1e-9);
    let new_disp = (disp.0 * 1.2, disp.1 * 1.2);
    let old_origin = (
        preview_center_offset(disp.0, container.0) + pan.0,
        preview_center_offset(disp.1, container.1) + pan.1,
    );
    let new_origin = (
        preview_center_offset(new_disp.0, container.0) + new_pan.0,
        preview_center_offset(new_disp.1, container.1) + new_pan.1,
    );
    let before_x = (cursor.0 - old_origin.0) / disp.0;
    let after_x = (cursor.0 - new_origin.0) / new_disp.0;
    let before_y = (cursor.1 - old_origin.1) / disp.1;
    let after_y = (cursor.1 - new_origin.1) / new_disp.1;
    assert!((before_x - after_x).abs() < 1e-6, "{before_x} vs {after_x}");
    assert!((before_y - after_y).abs() < 1e-6, "{before_y} vs {after_y}");
    // 缩到「适应窗口」：图片不再溢出 → 平移归零
    let (_, fitted) = cursor_zoom(1.0, fit, disp, container, pan, cursor, 0.1).unwrap();
    assert_eq!(fitted, (0.0, 0.0));
    // 从 1:1 放大整整一档，正好回到 1:1 时吸附哨兵 0.0
    let (to_one_to_one, _) = cursor_zoom(1.0, fit, disp, container, pan, cursor, 2.0).unwrap();
    assert_eq!(to_one_to_one, 0.0);
    // 尺寸 / 倍率不合法 → None（调用方不用重绘）
    assert!(cursor_zoom(1.0, fit, (0.0, 0.0), container, pan, cursor, 1.2).is_none());
    assert!(cursor_zoom(1.0, fit, disp, container, pan, cursor, 0.0).is_none());
}
#[test]
fn test_region_bbox_from_drag_normalizes_and_clamps() {
    // 图片显示 div 在窗口里 (100,50) 起、800x600；拖 (300,200)→(500,350)
    let b = region_bbox_from_drag(
        (300.0, 200.0),
        (500.0, 350.0),
        (100.0, 50.0, 800.0, 600.0),
    )
    .unwrap();
    assert!((b.x1 - 0.25).abs() < 1e-6);
    assert!((b.y1 - 0.25).abs() < 1e-6);
    assert!((b.x2 - 0.5).abs() < 1e-6);
    assert!((b.y2 - 0.5).abs() < 1e-6);

    // 反向拖拽（终点在起点左上）：仍然规范化成左上/右下
    let b = region_bbox_from_drag(
        (500.0, 350.0),
        (300.0, 200.0),
        (100.0, 50.0, 800.0, 600.0),
    )
    .unwrap();
    assert!(b.x1 <= b.x2 && b.y1 <= b.y2);
    assert!((b.x1 - 0.25).abs() < 1e-6 && (b.y2 - 0.5).abs() < 1e-6);

    // 拖出图片显示区：夹到 0-1
    let b = region_bbox_from_drag(
        (-200.0, -100.0),
        (2000.0, 1500.0),
        (100.0, 50.0, 800.0, 600.0),
    )
    .unwrap();
    assert_eq!((b.x1, b.y1, b.x2, b.y2), (0.0, 0.0, 1.0, 1.0));

    // 图片未布局（宽高为 0）：None
    assert!(region_bbox_from_drag((0.0, 0.0), (10.0, 10.0), (0.0, 0.0, 0.0, 0.0)).is_none());
}

/// 回归（用户报「框选时鼠标位置和框的位置不在一个地方」）：GPUI 鼠标事件给的是**窗口**
/// 坐标，而叠加框画在图片显示 div 的坐标系里。两者必须锚在同一个元素上——这里的
/// `image_rect` 就是那个 div 在窗口里的 bounds（由它自己的 `on_prepaint` 实测），
/// 里面已经包含了视口在窗口中的原点（约 313,80：左活动栏 48 + 左停靠区 265、标题栏 36
/// + 顶栏 44）与图片居中/平移偏移。换任何窗口尺寸、侧栏宽度、缩放平移，框都跟着走。
#[test]
fn test_region_bbox_from_drag_anchors_to_image_rect_in_window_space() {
    // 图片 div 落在窗口 (413,130)，尺寸 800x600（= 视口原点 313,80 + 视口内偏移 100,50）
    let image_rect = (413.0, 130.0, 800.0, 600.0);

    // 拖拽起点恰好是图片左上角 → bbox 从 0,0 开始；终点 (613,280) → +200,+150 = 25%
    let b = region_bbox_from_drag((413.0, 130.0), (613.0, 280.0), image_rect).unwrap();
    assert!((b.x1 - 0.0).abs() < 1e-6 && (b.y1 - 0.0).abs() < 1e-6);
    assert!((b.x2 - 0.25).abs() < 1e-6 && (b.y2 - 0.25).abs() < 1e-6);

    // 侧栏/窗口变化 → image_rect 变了，同样的物理拖拽（窗口坐标 +Δ）结果不变：
    // 原点是绝对窗口坐标，偏移多少跟着挪多少
    let shifted = region_bbox_from_drag((913.0, 530.0), (1113.0, 680.0), (913.0, 530.0, 800.0, 600.0))
        .unwrap();
    assert_eq!(
        (b.x1, b.y1, b.x2, b.y2),
        (shifted.x1, shifted.y1, shifted.x2, shifted.y2),
    );

    // 反例（旧 bug 口径）：把窗口坐标直接当「图片内坐标」用，框会整体偏到右下——
    // 明确钉住「不能那样」
    let wrong = region_bbox_from_drag((413.0, 130.0), (613.0, 280.0), (0.0, 0.0, 800.0, 600.0))
        .unwrap();
    assert!(
        (wrong.x1 - b.x1).abs() > 0.4,
        "旧口径应当明显偏移（x1 {} vs {}）",
        wrong.x1,
        b.x1
    );
}

/// Shift 快捷键（用户要求）：按住 Shift + 左键拖拽 = 画框，不必先开工具条 toggle。
#[test]
fn test_starts_region_drag_accepts_toggle_or_shift() {
    // toggle 开 / 按住 Shift，任一即进入画框；两者都没有才是平移
    assert!(starts_region_drag(true, false));
    assert!(starts_region_drag(false, true));
    assert!(starts_region_drag(true, true));
    assert!(!starts_region_drag(false, false));
}

#[test]
fn test_region_hint_text_mentions_shift_and_active_mode() {
    // 常驻态必须把 Shift 快捷键写出来（「在界面上用文字提示」这条需求本身就是它）
    let idle = region_hint_text(false, false, false);
    assert!(idle.contains("Shift"), "常驻提示要提到 Shift：{idle}");
    assert!(idle.contains("拖拽"), "常驻提示要说明操作方式：{idle}");

    // 按住 Shift 与常驻是两种文案：用户要能看出「现在按着 Shift」
    let held = region_hint_text(false, true, false);
    assert!(held.contains("Shift") && held != idle, "按住 Shift 应有独立文案：{held}");

    // 显式框选模式：说明松开即识别
    let active = region_hint_text(true, false, false);
    assert!(active.contains("框选识别已开启"), "开启态文案：{active}");
    assert!(active.contains("松开"), "开启态要说明松开即识别：{active}");

    // 模式优先于 Shift 态（开着 toggle 时按 Shift 不改文案）
    assert_eq!(region_hint_text(true, true, false), active);

    // 拖拽中：必须把「Esc 可取消」写出来（用户报过「Shift 框选不能取消」）
    let dragging = region_hint_text(false, true, true);
    assert!(dragging.contains("Esc"), "拖拽中要提示 Esc 取消：{dragging}");
    assert!(
        region_hint_text(true, false, true) == dragging,
        "拖拽态与进入方式无关（toggle 或 Shift 都同一句）"
    );
}

#[test]
fn test_region_escape_action_priority() {
    use crate::model::region::{RegionEscape, is_region_result_current, region_escape_action};
    // 拖拽中优先取消拖拽（无论是否有框、是否开启框选模式）
    assert_eq!(region_escape_action(true, true, true), RegionEscape::CancelDrag);
    assert_eq!(region_escape_action(true, true, false), RegionEscape::CancelDrag);
    assert_eq!(region_escape_action(true, false, true), RegionEscape::CancelDrag);
    assert_eq!(region_escape_action(true, false, false), RegionEscape::CancelDrag);
    // 已有框（或在途框选识别）时清框，不直接退出框选模式
    assert_eq!(region_escape_action(false, true, true), RegionEscape::ClearBox);
    assert_eq!(region_escape_action(false, true, false), RegionEscape::ClearBox);
    // 仅开启框选模式且无框时退出框选模式
    assert_eq!(region_escape_action(false, false, true), RegionEscape::ExitMode);
    // 全无时交由下游 Esc 链处理
    assert_eq!(region_escape_action(false, false, false), RegionEscape::None);

    // 在途框选识别世代守卫
    assert!(is_region_result_current(3, 3, 7, 7));
    assert!(!is_region_result_current(3, 4, 7, 7));
    assert!(!is_region_result_current(3, 3, 7, 8));
}

#[test]
fn test_preview_dynamic_fit_and_centering() {
    // 模拟用户截图场景：原图 7232 x 5424 (4:3)
    let natural_w = 7232.0;
    let natural_h = 5424.0;
    let pad = 16.0;

    // 视口容器 1: 宽 1400, 高 900
    let container_w = 1400.0;
    let container_h = 900.0;
    let inner_w = container_w - pad * 2.0; // 1368.0
    let inner_h = container_h - pad * 2.0; // 868.0

    let fit = fit_scale(inner_w, inner_h, natural_w, natural_h);
    let disp_w = natural_w * fit;
    let disp_h = natural_h * fit;

    let offset_x = preview_center_offset(disp_w, container_w);
    let offset_y = preview_center_offset(disp_h, container_h);

    // 图片应该严格居中：左右留白相等，上下留白相等
    let left_margin = offset_x;
    let right_margin = container_w - (offset_x + disp_w);
    assert!((left_margin - right_margin).abs() < 1e-6, "水平方向必须严格居中");

    let top_margin = offset_y;
    let bottom_margin = container_h - (offset_y + disp_h);
    assert!((top_margin - bottom_margin).abs() < 1e-6, "垂直方向必须严格居中");

    // 视口容器 2: 窗口最大化或边栏折叠后动态变大到宽 1750, 高 1100
    let new_container_w = 1750.0;
    let new_container_h = 1100.0;
    let new_inner_w = new_container_w - pad * 2.0;
    let new_inner_h = new_container_h - pad * 2.0;

    let new_fit = fit_scale(new_inner_w, new_inner_h, natural_w, natural_h);
    assert!(new_fit > fit, "容器变大后 fit 比例必须动态增大");

    let new_disp_w = natural_w * new_fit;
    let new_disp_h = natural_h * new_fit;
    let new_offset_x = preview_center_offset(new_disp_w, new_container_w);
    let new_offset_y = preview_center_offset(new_disp_h, new_container_h);

    let new_left_margin = new_offset_x;
    let new_right_margin = new_container_w - (new_offset_x + new_disp_w);
    assert!((new_left_margin - new_right_margin).abs() < 1e-6, "变大后水平方向必须仍然严格居中");

    let new_top_margin = new_offset_y;
    let new_bottom_margin = new_container_h - (new_offset_y + new_disp_h);
    assert!((new_top_margin - new_bottom_margin).abs() < 1e-6, "变大后垂直方向必须仍然严格居中");
}

#[test]
fn test_subject_center_fills_and_centers() {
    // 4000x3000 原图，视口 1000x800，适应后 disp = 968x726（内边距 16）
    let natural = (4000.0, 3000.0);
    let container = (1000.0, 800.0);
    let fit = preview_fit(container, natural);
    // 画面正中一个 20%x20% 的主体
    let bbox = (0.40, 0.40, 0.60, 0.60);
    let (zoom, pan) = subject_center_transform(bbox, natural, container, fit).unwrap();

    let scale = effective_zoom(zoom, fit) * fit;
    let disp = (natural.0 * scale, natural.1 * scale);
    let cx = (bbox.0 + bbox.2) / 2.0 * natural.0;
    let cy = (bbox.1 + bbox.3) / 2.0 * natural.1;
    let screen_x = preview_center_offset(disp.0, container.0) + pan.0 + cx * scale;
    let screen_y = preview_center_offset(disp.1, container.1) + pan.1 + cy * scale;
    assert!(
        (screen_x - container.0 / 2.0).abs() < 1e-6,
        "主体中心必须落在视口水平中心（{screen_x}）"
    );
    assert!(
        (screen_y - container.1 / 2.0).abs() < 1e-6,
        "主体中心必须落在视口垂直中心（{screen_y}）"
    );

    // 主体占视口 70%（受两边中较小者约束：这里水平方向是约束边）
    let box_w = (bbox.2 - bbox.0) * natural.0 * scale;
    let box_h = (bbox.3 - bbox.1) * natural.1 * scale;
    let fill = (box_w / container.0).max(box_h / container.1);
    assert!(
        (fill - SUBJECT_FILL).abs() < 1e-6,
        "主体应占视口 {SUBJECT_FILL}，实测 {fill}"
    );
}

#[test]
fn test_subject_center_clamps_at_image_edge() {
    // 左上角的主体：居中会把图片边缘拉进视口，必须被 clamp_pan_axis 收住
    let natural = (4000.0, 3000.0);
    let container = (1000.0, 800.0);
    let fit = preview_fit(container, natural);
    let bbox = (0.0, 0.0, 0.15, 0.15);
    let (zoom, pan) = subject_center_transform(bbox, natural, container, fit).unwrap();
    let scale = effective_zoom(zoom, fit) * fit;
    let disp = (natural.0 * scale, natural.1 * scale);
    // 图片左边缘不能进入视口：offset_x <= 0
    let offset_x = preview_center_offset(disp.0, container.0) + pan.0;
    assert!(offset_x <= 1e-6, "图片左边缘不能进入视口（offset={offset_x}）");
    // 且确实顶到了左边界（不是被居中逻辑拉回中间）
    assert!(offset_x.abs() < 1e-6, "角落主体应贴边而不是居中（offset={offset_x}）");
    assert_eq!(pan.0, clamp_pan_axis(disp.0, container.0, pan.0));
}

#[test]
fn test_subject_center_degenerate_inputs_return_none() {
    let natural = (4000.0, 3000.0);
    let container = (1000.0, 800.0);
    let fit = preview_fit(container, natural);
    // 零尺寸框 / 非尺寸视口 / 非法 fit 都不该产出变换
    assert!(subject_center_transform((0.4, 0.4, 0.4, 0.6), natural, container, fit).is_none());
    assert!(subject_center_transform((0.4, 0.4, 0.6, 0.6), natural, (0.0, 800.0), fit).is_none());
    assert!(subject_center_transform((0.4, 0.4, 0.6, 0.6), (0.0, 0.0), container, fit).is_none());
    assert!(subject_center_transform((0.4, 0.4, 0.6, 0.6), natural, container, 0.0).is_none());
}

#[test]
fn test_subject_center_respects_zoom_upper_bound() {
    // 极小主体（1% 边长）在 24MP 图上：算出来的倍率会撞 1:1 上限，不能无限放大
    let natural = (6000.0, 4000.0);
    let container = (1200.0, 900.0);
    let fit = preview_fit(container, natural);
    let bbox = (0.5, 0.5, 0.51, 0.51);
    let (zoom, _) = subject_center_transform(bbox, natural, container, fit).unwrap();
    let (lo, hi) = zoom_bounds(fit);
    let effective = effective_zoom(zoom, fit);
    assert!(effective >= lo && effective <= hi, "倍率 {effective} 必须落在 {lo}..{hi}");
    assert!(effective > 1.0, "小主体必须放大（{effective}）");
}

#[test]
fn test_render_name_template() {
    let ctx = NameTemplateContext {
        name: "IMG_001".to_string(),
        species: Some("红嘴相思鸟".to_string()),
        date: Some("2026:05:01 12:00:00".to_string()),
        camera: Some("Nikon Z9".to_string()),
        seq: 7,
    };
    let rendered = render_name_template("{seq}_{species}_{unknown}", &ctx);
    assert_eq!(rendered, "007_红嘴相思鸟_{unknown}");

    // 清洗与兜底
    let rendered_clean = render_name_template("{name} <bad> / \\", &ctx);
    assert_eq!(rendered_clean, "IMG_001 bad");
}
// ── 筛选栏下拉（排序方式 / 列数）──

#[test]
fn test_sort_option_value_round_trip() {
    for sort in [
        SortBy::FileName,
        SortBy::DateTaken,
        SortBy::FileSize,
        SortBy::Rating,
        SortBy::Modified,
        SortBy::LowestConfidence,
    ] {
        assert_eq!(sort_by_from_value(sort_by_value(sort)), sort);
    }
    // 选项表本身也要能和枚举对上（漏一个就会在下拉里少一项）
    assert_eq!(SORT_OPTIONS.len(), 6);
    for (value, _) in SORT_OPTIONS {
        assert_eq!(sort_by_value(sort_by_from_value(value)), value);
    }
}

#[test]
fn test_sort_by_from_value_falls_back_to_file_name() {
    assert_eq!(sort_by_from_value("nope"), SortBy::FileName);
    assert_eq!(sort_by_from_value(""), SortBy::FileName);
}

#[test]
fn test_sort_options_labels_are_unique_and_non_empty() {
    let mut values: Vec<&str> = SORT_OPTIONS.iter().map(|(v, _)| *v).collect();
    values.sort_unstable();
    values.dedup();
    assert_eq!(values.len(), SORT_OPTIONS.len(), "排序 value 有重复");

    let mut labels: Vec<&str> = SORT_OPTIONS.iter().map(|(_, l)| *l).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), SORT_OPTIONS.len(), "排序 label 有重复");
    assert!(labels.iter().all(|l| !l.is_empty()));
}

#[test]
fn test_grid_columns_from_value_clamps_and_falls_back() {
    assert_eq!(grid_columns_from_value("2"), 2);
    assert_eq!(grid_columns_from_value("5"), 5);
    assert_eq!(grid_columns_from_value("9"), 5);
    assert_eq!(grid_columns_from_value("1"), 2);
    assert_eq!(grid_columns_from_value("abc"), 4);
    assert_eq!(grid_columns_from_value(""), 4);
    // 选项表覆盖 2–5 全部取值
    assert_eq!(GRID_COL_OPTIONS.len(), 4);
    for (value, label) in GRID_COL_OPTIONS {
        let cols = grid_columns_from_value(value);
        assert_eq!(cols.to_string(), value);
        assert_eq!(label, format!("{cols} 列"));
    }
}
