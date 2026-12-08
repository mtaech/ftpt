//! 手动框选识别（漏检补充）的纯逻辑：触发条件与界面提示文案。
//!
//! 两种进入方式：工具条「框选」toggle（`AppState::region_select`），或直接**按住 Shift +
//! 左键拖拽**（不改 toggle 状态）。这里只放可单测的判定与文案；事件接线在
//! `views/preview.rs`（鼠标修饰符在 `MouseDownEvent::modifiers.shift`）。

/// 左键按下时是否进入「画框」而不是「平移」。
///
/// 显式开了框选模式，或按住 Shift——后者让用户不必先去工具条找那个 toggle。
pub fn starts_region_drag(region_select: bool, shift_held: bool) -> bool {
    region_select || shift_held
}

/// Esc 在预览区对「框选」的处置（用户报过「Shift 框选不能取消」「框选识图没法取消已画框」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionEscape {
    /// 正在拖拽画框：取消这次拖拽（框还没提交，识别也不会触发）
    CancelDrag,
    /// 框已经画出来了或框选识别正在进行中：清掉框并作废在途识别
    ClearBox,
    /// 已开启框选模式但当前无框：退出框选模式
    ExitMode,
    /// 没有可处置的框选状态
    None,
}

/// 按优先级决定 Esc 该做什么：**进行中的拖拽 > 已画出的框/在途框选识别 > 框选模式开关**。
///
/// 逐级退回：第一次按 Esc 取消正在拖或刚画好的框（不直接把用户踢回网格），
/// 再按一次 Esc 退出框选模式，第三次才走预览回网格。
pub fn region_escape_action(dragging: bool, has_box: bool, region_select: bool) -> RegionEscape {
    if dragging {
        RegionEscape::CancelDrag
    } else if has_box {
        RegionEscape::ClearBox
    } else if region_select {
        RegionEscape::ExitMode
    } else {
        RegionEscape::None
    }
}

/// 框选识别后台返回结果是否仍然有效（防止用户取消或切图/重扫后迟到结果被写回）。
pub fn is_region_result_current(
    started_scan_gen: u64,
    current_scan_gen: u64,
    started_region_gen: u64,
    current_region_gen: u64,
) -> bool {
    started_scan_gen == current_scan_gen && started_region_gen == current_region_gen
}

/// 换了一张照片以后，之前手动拖出来的框必须作废。
///
/// 框是相对**当时那张图**归一化的（region_bbox_from_drag 输出 0-1 相对坐标），
/// 留到下一张上既画错位置，也会让人以为「这一张已经有框选结果」。
/// 用户报过「手动切换图片后，手动拖拽的框体没有消失还存在」。
pub fn region_overlay_outdated(previous_primary: Option<usize>, current_primary: Option<usize>) -> bool {
    previous_primary != current_primary
}

/// 预览区左上角常驻文字提示（把 Shift 这条快捷键摆在界面上，而不是只藏在 tooltip 里）。
///
/// 四态：拖拽中 → 说明松手即识别、Esc 可取消（用户报过「不能取消」，所以必须写出来）；
/// 显式框选模式 → 说明当前拖拽就是画框；按住 Shift → 说明现在就能拖；都没按 → 常驻提示 Shift。
pub fn region_hint_text(region_select: bool, shift_held: bool, dragging: bool) -> &'static str {
    if dragging {
        "松开左键即框选识别 / 按 Esc 取消"
    } else if region_select {
        "框选识别已开启：左键拖拽画框，松开后识别"
    } else if shift_held {
        "已按住 Shift：左键拖拽即可框选识别"
    } else {
        "按住 Shift + 左键拖拽，框选识别补充主体"
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_region_overlay_is_outdated_only_when_photo_changes() {
        assert!(!region_overlay_outdated(Some(3), Some(3)), "同一张照片不动作");
        assert!(region_overlay_outdated(Some(3), Some(4)), "换图要作废");
        assert!(region_overlay_outdated(Some(3), None), "取消选择要作废");
        assert!(region_overlay_outdated(None, Some(3)), "重新选图要作废");
        assert!(!region_overlay_outdated(None, None), "都没选中不动作");
    }

    #[test]
    fn test_region_escape_and_result_generation_guard() {
        assert_eq!(region_escape_action(true, true, true), RegionEscape::CancelDrag);
        assert_eq!(region_escape_action(false, true, true), RegionEscape::ClearBox);
        assert_eq!(region_escape_action(false, false, true), RegionEscape::ExitMode);
        assert_eq!(region_escape_action(false, false, false), RegionEscape::None);
        assert!(is_region_result_current(1, 1, 2, 2));
        assert!(!is_region_result_current(1, 1, 2, 3));
        assert!(!is_region_result_current(1, 2, 2, 2));
    }
}
