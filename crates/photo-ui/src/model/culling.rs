//! 筛片导航的纯逻辑：标记前确定下一组、按文件身份恢复筛选后的位置。
use super::stacks::StackGroup;
use photo_domain::CaptureMeta;

/// 仅单选时返回原顺序中的下一组激活成员；组内格式不算下一张，末尾不循环。
pub fn next_group_after_mark(
    groups: &[StackGroup],
    active: Option<usize>,
    selected_count: usize,
) -> Option<usize> {
    if selected_count != 1 {
        return None;
    }
    let active = active?;
    let position = groups
        .iter()
        .position(|group| group.members.contains(&active))?;
    groups.get(position + 1).map(|group| group.active)
}

/// 优先按保存的完整路径恢复；文件失踪或被筛掉时选第一个有效可见项，不使用旧下标。
pub fn restore_visible_index(
    order: &[usize],
    items: &[CaptureMeta],
    saved_path: Option<&str>,
) -> Option<usize> {
    if let Some(saved) = saved_path {
        if let Some(index) = order.iter().copied().find(|&index| {
            items
                .get(index)
                .is_some_and(|meta| meta.primary_path == saved)
        }) {
            return Some(index);
        }
    }
    order
        .iter()
        .copied()
        .find(|&index| items.get(index).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{Capture, ImageFormat, SourceFile};
    fn group(members: &[usize], active: usize) -> StackGroup {
        StackGroup {
            key: format!("group-{active}"),
            members: members.to_vec(),
            active,
        }
    }
    fn meta(path: &str, index: usize) -> CaptureMeta {
        CaptureMeta::from_capture(
            &Capture {
                base_name: format!("photo-{index}"),
                primary_index: 0,
                source_files: vec![SourceFile {
                    path: path.into(),
                    format: ImageFormat::Jpeg,
                    file_size: Some(10),
                }],
            },
            index,
        )
    }
    #[test]
    fn test_next_group_skips_same_scene_formats() {
        let groups = vec![group(&[0, 1], 0), group(&[2, 3], 2), group(&[4], 4)];
        assert_eq!(next_group_after_mark(&groups, Some(1), 1), Some(2));
        assert_eq!(next_group_after_mark(&groups, Some(3), 1), Some(4));
    }
    #[test]
    fn test_next_group_never_advances_multiselection_or_loops() {
        let groups = vec![group(&[0], 0), group(&[1], 1)];
        assert_eq!(next_group_after_mark(&groups, Some(0), 2), None);
        assert_eq!(next_group_after_mark(&groups, Some(1), 1), None);
        assert_eq!(next_group_after_mark(&groups, None, 1), None);
        assert_eq!(next_group_after_mark(&groups, Some(99), 1), None);
    }
    #[test]
    fn test_restore_follows_path_after_reordering() {
        let items = vec![
            meta("/photos/a.jpg", 0),
            meta("/photos/b.jpg", 1),
            meta("/photos/c.jpg", 2),
        ];
        assert_eq!(
            restore_visible_index(&[2, 0, 1], &items, Some("/photos/b.jpg")),
            Some(1)
        );
    }
    #[test]
    fn test_restore_missing_or_filtered_path_uses_first_visible_item() {
        let items = vec![meta("/photos/a.jpg", 0), meta("/photos/b.jpg", 1)];
        assert_eq!(
            restore_visible_index(&[1], &items, Some("/photos/a.jpg")),
            Some(1)
        );
        assert_eq!(
            restore_visible_index(&[1, 0], &items, Some("/photos/missing.jpg")),
            Some(1)
        );
        assert_eq!(restore_visible_index(&[88, 0], &items, None), Some(0));
        assert_eq!(
            restore_visible_index(&[], &items, Some("/photos/a.jpg")),
            None
        );
    }
}
