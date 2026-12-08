//! 堆叠分组纯逻辑（对应 §4.3）。

use photo_domain::CaptureMeta;
use std::collections::{HashMap, HashSet};

use super::burst::parse_exif_date;

/// 堆叠组：网格中的一个显示项
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackGroup {
    /// 分组键：ByFileName = baseName 或 baseName@dir；ByTime = `t-<最早时间戳>`；None = `i-<下标>`
    pub key: String,
    /// 成员下标（captures.items 下标，size >= 1）
    pub members: Vec<usize>,
    /// 激活成员下标（默认主格式优先，可手动覆盖）
    pub active: usize,
}

/// 主格式优先级：JPEG 出图优先；RAW/其他排最后
pub const PRIMARY_ORDER: &[&str] = &[
    "jpg", "jpeg", "png", "tif", "tiff", "gif", "webp", "bmp", "heic", "heif", "avif",
];

/// 连拍/同组照片堆叠时间窗（毫秒）
pub const STACK_TIME_GAP_MS: i64 = 2000;

fn ext_of(path: &str) -> String {
    if let Some(pos) = path.rfind('.') {
        let ext = &path[pos + 1..];
        if !ext.contains('/') && !ext.contains('\\') {
            return ext.to_ascii_lowercase();
        }
    }
    String::new()
}

fn dir_of(path: &str) -> &str {
    if let Some(pos) = path.rfind(|c| c == '/' || c == '\\') {
        &path[..pos]
    } else {
        ""
    }
}

/// 选主成员：按主路径真实扩展名在 PRIMARY_ORDER 中取最优；全部未命中回退组内首个成员
pub fn pick_primary(members: &[usize], items: &[CaptureMeta]) -> usize {
    if members.is_empty() {
        return 0;
    }
    let mut best = members[0];
    let mut best_rank = usize::MAX;

    for &i in members {
        if let Some(item) = items.get(i) {
            let ext = ext_of(&item.primary_path);
            if let Some(rank) = PRIMARY_ORDER.iter().position(|&x| x == ext) {
                if rank < best_rank {
                    best_rank = rank;
                    best = i;
                }
            }
        }
    }

    best
}

/// 不堆叠：每成员独立成组
pub fn group_singles(indices: &[usize]) -> Vec<StackGroup> {
    indices
        .iter()
        .map(|&i| StackGroup {
            key: format!("i-{i}"),
            members: vec![i],
            active: i,
        })
        .collect()
}

/// 同文件名堆叠：显示序下标按 (父目录, baseName) 分组
pub fn group_stacks(indices: &[usize], items: &[CaptureMeta]) -> Vec<StackGroup> {
    struct Bucket {
        dir: String,
        stem: String,
        members: Vec<usize>,
    }

    let mut buckets: HashMap<String, Bucket> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut dirs_per_stem: HashMap<String, HashSet<String>> = HashMap::new();

    for &i in indices {
        let Some(item) = items.get(i) else { continue };
        let stem = item.base_name.clone();
        if stem.is_empty() {
            continue;
        }
        let dir = dir_of(&item.primary_path).to_string();
        let bucket_key = format!("{dir}\0{stem}");

        if let Some(bucket) = buckets.get_mut(&bucket_key) {
            bucket.members.push(i);
        } else {
            buckets.insert(
                bucket_key.clone(),
                Bucket {
                    dir: dir.clone(),
                    stem: stem.clone(),
                    members: vec![i],
                },
            );
            order.push(bucket_key);
        }

        dirs_per_stem.entry(stem).or_default().insert(dir);
    }

    let pos_of: HashMap<usize, usize> = indices.iter().enumerate().map(|(p, &i)| (i, p)).collect();
    let mut groups: Vec<(StackGroup, usize)> = Vec::new();

    for bucket_key in order {
        let b = buckets.remove(&bucket_key).unwrap();
        let key = if dirs_per_stem.get(&b.stem).map_or(0, |s| s.len()) > 1 {
            format!("{}@{}", b.stem, b.dir)
        } else {
            b.stem
        };

        let mut pos = usize::MAX;
        for &m in &b.members {
            if let Some(&p) = pos_of.get(&m) {
                if p < pos {
                    pos = p;
                }
            }
        }

        let active = pick_primary(&b.members, items);
        groups.push((
            StackGroup {
                key,
                members: b.members,
                active,
            },
            pos,
        ));
    }

    groups.sort_by_key(|(_, pos)| *pos);
    groups.into_iter().map(|(g, _)| g).collect()
}

/// 同组照片堆叠：按拍摄时间聚类，相邻时间戳差 <= gap_ms 归为同组
pub fn group_by_time(indices: &[usize], items: &[CaptureMeta], gap_ms: i64) -> Vec<StackGroup> {
    struct TimedItem {
        idx: usize,
        t: i64,
    }

    let mut with_time: Vec<TimedItem> = Vec::new();
    let mut no_time: Vec<usize> = Vec::new();

    for &i in indices {
        let date_taken = items.get(i).and_then(|meta| meta.date_taken.as_deref());
        match parse_exif_date(date_taken) {
            Some(t) => with_time.push(TimedItem { idx: i, t }),
            None => no_time.push(i),
        }
    }

    // 稳定按时间排序（同时间戳保持显示序）
    with_time.sort_by_key(|item| item.t);

    struct Cluster {
        members: Vec<usize>,
        t0: i64,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut t0 = 0i64;
    let mut prev_t: Option<i64> = None;

    for item in with_time {
        if !cur.is_empty() && prev_t.is_some_and(|pt| item.t - pt > gap_ms) {
            clusters.push(Cluster {
                members: std::mem::take(&mut cur),
                t0,
            });
        }
        if cur.is_empty() {
            t0 = item.t;
        }
        cur.push(item.idx);
        prev_t = Some(item.t);
    }
    if !cur.is_empty() {
        clusters.push(Cluster { members: cur, t0 });
    }

    let pos_of: HashMap<usize, usize> = indices.iter().enumerate().map(|(p, &i)| (i, p)).collect();
    let mut groups: Vec<(StackGroup, usize)> = Vec::new();

    for c in clusters {
        let mut pos = usize::MAX;
        for &m in &c.members {
            if let Some(&p) = pos_of.get(&m) {
                if p < pos {
                    pos = p;
                }
            }
        }
        let active = pick_primary(&c.members, items);
        groups.push((
            StackGroup {
                key: format!("t-{t0}", t0 = c.t0),
                members: c.members,
                active,
            },
            pos,
        ));
    }

    for i in no_time {
        let pos = pos_of.get(&i).copied().unwrap_or(usize::MAX);
        groups.push((
            StackGroup {
                key: format!("x-{i}"),
                members: vec![i],
                active: i,
            },
            pos,
        ));
    }

    groups.sort_by_key(|(_, pos)| *pos);
    groups.into_iter().map(|(g, _)| g).collect()
}

/// 单张照片的紧凑格式短标签（网格徽标与堆叠成员切换条共用）。
///
/// - `JPEG` / `JPG` 归一为 `"JPG"`；
/// - `OTHER`（视频等）取主路径真实大写扩展名（无扩展名回落 `"视频"`）；
/// - 其余格式直接大写返回（如 `"ARW"` / `"NEF"` / `"CR3"` / `"RW2"` / `"PNG"`）。
pub fn format_short_label(meta: &CaptureMeta) -> String {
    let fmt = meta.primary_format.trim();
    if fmt.eq_ignore_ascii_case("JPEG") || fmt.eq_ignore_ascii_case("JPG") {
        return "JPG".to_string();
    }
    if fmt.eq_ignore_ascii_case("OTHER") || fmt.is_empty() {
        let ext = ext_of(&meta.primary_path);
        if !ext.is_empty() {
            return ext.to_ascii_uppercase();
        }
        return if fmt.eq_ignore_ascii_case("OTHER") {
            "视频".to_string()
        } else {
            String::new()
        };
    }
    fmt.to_ascii_uppercase()
}

/// 判断堆叠组是否为「同画面多格式堆叠」（全部有效成员位于同一目录且 `base_name` 相同，如 JPG+ARW）。
pub fn is_format_stack(group: &StackGroup, items: &[CaptureMeta]) -> bool {
    if group.members.len() <= 1 {
        return false;
    }
    let mut first: Option<(&str, &str)> = None;
    let mut valid_count = 0usize;
    for &idx in &group.members {
        let Some(meta) = items.get(idx) else {
            continue;
        };
        if meta.base_name.is_empty() {
            return false;
        }
        let key = (dir_of(&meta.primary_path), meta.base_name.as_str());
        match first {
            None => first = Some(key),
            Some(ref f) if f != &key => return false,
            Some(_) => {}
        }
        valid_count += 1;
    }
    valid_count > 1
}

/// 计算堆叠组的语义角标文案：
/// - 单张组返回 `None`；
/// - 同画面多格式堆叠返回精确格式组合（如 `JPG+ARW` / `JPG+CR3` / `JPG+RAW`）；
/// - 跨快门连拍堆叠返回 `连拍 ×N`。
pub fn stack_badge_label(group: &StackGroup, items: &[CaptureMeta]) -> Option<String> {
    if group.members.len() <= 1 {
        return None;
    }
    if is_format_stack(group, items) {
        let mut formats: Vec<String> = Vec::new();
        // 按主格式优先顺序排列（JPG 在前、RAW 在后），确保角标稳定可读
        let mut ordered_members = group.members.clone();
        ordered_members.sort_by_key(|&idx| {
            let ext = items
                .get(idx)
                .map(|m| ext_of(&m.primary_path))
                .unwrap_or_default();
            PRIMARY_ORDER
                .iter()
                .position(|&x| x == ext)
                .unwrap_or(usize::MAX)
        });
        for idx in ordered_members {
            let Some(meta) = items.get(idx) else {
                continue;
            };
            let label = format_short_label(meta);
            if !label.is_empty() && !formats.iter().any(|existing| existing == &label) {
                formats.push(label);
            }
        }
        return Some(match formats.len() {
            0 | 1 => format!("堆叠 ×{}", group.members.len()),
            2 => format!("{}+{}", formats[0], formats[1]),
            3 => format!("{}+{}+{}", formats[0], formats[1], formats[2]),
            _ => format!("{}+{} +{}", formats[0], formats[1], formats.len() - 2),
        });
    }
    Some(format!("连拍 ×{}", group.members.len()))
}

/// 堆叠成员切换条里单项芯片的短文案：
/// - 同画面多格式堆叠显示精确格式（如 `JPG` / `ARW`）；
/// - 连拍堆叠显示 1 基帧序号（`1` / `2` / `3`）。
pub fn stack_member_chip_label(
    group: &StackGroup,
    member_pos: usize,
    item_idx: usize,
    items: &[CaptureMeta],
) -> String {
    if is_format_stack(group, items) {
        if let Some(meta) = items.get(item_idx) {
            let fmt = format_short_label(meta);
            if !fmt.is_empty() {
                return fmt;
            }
        }
    }
    format!("{}", member_pos + 1)
}

/// 成员切换条窗口化：连拍帧数超出 `max_chips` 时围绕当前激活帧居中截取连续窗口，
/// 避免超长连拍把网格卡片底带撑爆。
pub fn visible_stack_member_positions(
    total: usize,
    active_pos: usize,
    max_chips: usize,
) -> Vec<usize> {
    if total == 0 || max_chips == 0 {
        return Vec::new();
    }
    if total <= max_chips {
        return (0..total).collect();
    }
    let clamped_active = active_pos.min(total - 1);
    let half = max_chips / 2;
    let start = clamped_active
        .saturating_sub(half)
        .min(total - max_chips);
    (start..start + max_chips).collect()
}

#[cfg(test)]
mod display_tests {
    use super::*;
    use photo_domain::{Capture, ImageFormat, SourceFile};
    use std::path::PathBuf;

    fn make_meta(path: &str, base: &str, format: ImageFormat) -> CaptureMeta {
        CaptureMeta::from_capture(
            &Capture {
                base_name: base.to_string(),
                source_files: vec![SourceFile {
                    path: PathBuf::from(path),
                    format,
                    file_size: Some(2048),
                }],
                primary_index: 0,
            },
            0,
        )
    }

    #[test]
    fn test_format_stack_badge_and_member_chips() {
        let items = vec![
            make_meta("/p/DSC04812.ARW", "DSC04812", ImageFormat::Raw("ARW".into())),
            make_meta("/p/DSC04812.JPG", "DSC04812", ImageFormat::Jpeg),
        ];
        let group = StackGroup {
            key: "DSC04812".to_string(),
            members: vec![0, 1],
            active: 1,
        };
        assert!(is_format_stack(&group, &items));
        assert_eq!(
            stack_badge_label(&group, &items).as_deref(),
            Some("JPG+ARW")
        );
        assert_eq!(stack_member_chip_label(&group, 0, 0, &items), "ARW");
        assert_eq!(stack_member_chip_label(&group, 1, 1, &items), "JPG");
    }

    #[test]
    fn test_burst_stack_badge_and_windowing() {
        let items = vec![
            make_meta("/p/DSC04812.JPG", "DSC04812", ImageFormat::Jpeg),
            make_meta("/p/DSC04813.JPG", "DSC04813", ImageFormat::Jpeg),
            make_meta("/p/DSC04814.JPG", "DSC04814", ImageFormat::Jpeg),
        ];
        let group = StackGroup {
            key: "t-1000".to_string(),
            members: vec![0, 1, 2],
            active: 0,
        };
        assert!(!is_format_stack(&group, &items));
        assert_eq!(
            stack_badge_label(&group, &items).as_deref(),
            Some("连拍 ×3")
        );
        assert_eq!(stack_member_chip_label(&group, 0, 0, &items), "1");
        assert_eq!(stack_member_chip_label(&group, 2, 2, &items), "3");

        assert_eq!(visible_stack_member_positions(3, 1, 5), vec![0, 1, 2]);
        assert_eq!(visible_stack_member_positions(10, 0, 5), vec![0, 1, 2, 3, 4]);
        assert_eq!(visible_stack_member_positions(10, 5, 5), vec![3, 4, 5, 6, 7]);
        assert_eq!(visible_stack_member_positions(10, 9, 5), vec![5, 6, 7, 8, 9]);
    }
}
