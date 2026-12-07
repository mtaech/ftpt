//! 胶片条几何与「切图自动定位」的纯逻辑（对应 §9.6）。
//!
//! 抽出来的原因：这三处数字（项宽 / 间距 / 左右 padding）以前只写在 `views/filmstrip.rs` 里，
//! 而「把当前那张滚进可视区」需要在状态层按同一套公式反推偏移量——两处各写一遍必然漂移。

/// 缩略图项宽（px，手册 §9.6）
pub const THUMB_W: f32 = 96.0;
/// 缩略图间距（px，手册 §9.6）
pub const THUMB_GAP: f32 = 6.0;
/// 胶片条内容左右内边距（px，两边各 8）
pub const PAD: f32 = 8.0;

/// 胶片条内容总宽：`n × 96 + (n−1) × 6 + 2 × 8`。
///
/// **横向滚动的内容必须显式撑宽**：flex 项默认被拉伸到容器宽，只给 `h_full()` 的横排内容
/// 撑不出滚动范围（滚动条拿到 0 长度）。
pub fn content_width(count: usize) -> f32 {
    count as f32 * THUMB_W + count.saturating_sub(1) as f32 * THUMB_GAP + PAD * 2.0
}

/// 第 `pos` 项左缘在**内容坐标**里的位置。
pub fn item_left(pos: usize) -> f32 {
    PAD + pos as f32 * (THUMB_W + THUMB_GAP)
}

/// 让 `[item_left, item_left + item_w]` 进入可视窗口所需的横向偏移（内容坐标，非负）；
/// **已经在窗口里就返回 `None`**（不动，免得每次渲染都把用户的滚动位置拉回来）。
///
/// `current` / `viewport_w` / `max_offset` 都是内容坐标的正数口径（视口左缘 = `current`）。
/// 定位策略是「尽量居中」：箭头键翻到窗口外那张时，前后邻居都还看得见。
pub fn ensure_visible_offset(
    current: f32,
    viewport_w: f32,
    max_offset: f32,
    item_left: f32,
    item_w: f32,
) -> Option<f32> {
    if viewport_w <= 0.0 {
        return None;
    }
    let visible_left = current;
    let visible_right = current + viewport_w;
    if item_left >= visible_left && item_left + item_w <= visible_right {
        return None;
    }
    let centered = item_left - (viewport_w - item_w) / 2.0;
    let target = centered.clamp(0.0, max_offset.max(0.0));
    if (target - current).abs() < 0.5 {
        return None;
    }
    Some(target)
}

/// 滚轮 → 新的胶片条横向偏移（gpui 的 `offset.x` 口径：向右滚为**负**，范围 `[-max_offset, 0]`）；
/// 返回 `None` 表示这一下滚轮不改变位置（增量可忽略，或已经在边界上）。
///
/// 为什么需要这层映射：胶片条只有横向可滚，而 `h_virtual_list` 内部
/// `.overflow_scroll().lock_scroll_axis()` 把滚动轴**锁死**——普通滚轮（不按 Shift）
/// 只给纵向增量，纵向增量不会转成横向，于是胶片条纹丝不动（只有 Shift+滚轮才动，
/// 那是平台层把纵向换成了 `delta.x`）。这里取**主导分量**映射到横向：
/// - 普通滚轮 → `delta_y`；Shift+滚轮 / 触控板横向滑动 → 平台已经给 `delta_x`
/// - 两个分量都非零（触控板斜向）→ 只取较大的那个，避免一次手势滚两倍
///
/// `max_offset` 是 gpui `ScrollHandle::max_offset()` 的正数口径（内容宽 − 视口宽）。
pub fn wheel_scroll_offset(
    current: f32,
    max_offset: f32,
    delta_x: f32,
    delta_y: f32,
) -> Option<f32> {
    let delta = if delta_x.abs() >= delta_y.abs() {
        delta_x
    } else {
        delta_y
    };
    if delta.abs() < 0.01 {
        return None;
    }
    // gpui 的 offset 只会落在 [-max, 0]：向右滚 → 更负。越界钳制自己做，
    // `ScrollHandle::set_offset` 不钳（它只写值，钳制发生在下一次布局）。
    let next = (current + delta).clamp(-max_offset.max(0.0), 0.0);
    ((next - current).abs() >= 0.01).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wheel_scroll_offset_uses_vertical_delta_without_shift() {
        // 普通滚轮：只有纵向增量（X11 口径：向下滚 delta_y < 0）→ 横向往右走
        assert_eq!(wheel_scroll_offset(0.0, 1000.0, 0.0, -150.0), Some(-150.0));
        assert_eq!(wheel_scroll_offset(-400.0, 1000.0, 0.0, -150.0), Some(-550.0));
        // 继续往下滚 → 再往右；往上滚 → 往回走，但不能越过 0
        assert_eq!(wheel_scroll_offset(-100.0, 1000.0, 0.0, -150.0), Some(-250.0));
        assert_eq!(wheel_scroll_offset(-100.0, 1000.0, 0.0, 150.0), Some(0.0));
    }

    #[test]
    fn test_wheel_scroll_offset_keeps_horizontal_delta_for_shift_and_trackpad() {
        // Shift+滚轮 / 触控板横向：平台已经换算到 delta_x，照旧直接用
        assert_eq!(wheel_scroll_offset(-500.0, 1000.0, 350.0, 0.0), Some(-150.0));
        // 已经在最左，再往回滚就是不动
        assert_eq!(wheel_scroll_offset(0.0, 1000.0, 350.0, 0.0), None);
        // 斜向手势：只认主导分量，不叠加（否则一次滚两倍）
        assert_eq!(wheel_scroll_offset(-500.0, 1000.0, 300.0, -40.0), Some(-200.0));
        assert_eq!(wheel_scroll_offset(-500.0, 1000.0, 40.0, -300.0), Some(-800.0));
    }

    #[test]
    fn test_wheel_scroll_offset_clamps_and_reports_no_change() {
        // 右边界：滚到底再往下滚 → 不动（None，调用方也不用重绘）
        assert_eq!(wheel_scroll_offset(-1000.0, 1000.0, 0.0, -150.0), None);
        // 左边界
        assert_eq!(wheel_scroll_offset(0.0, 1000.0, 0.0, 150.0), None);
        // 没有滚动范围（内容没撑满视口）
        assert_eq!(wheel_scroll_offset(0.0, 0.0, 0.0, -150.0), None);
        // 空的 / 亚像素增量
        assert_eq!(wheel_scroll_offset(-100.0, 1000.0, 0.0, 0.0), None);
        assert_eq!(wheel_scroll_offset(-100.0, 1000.0, 0.005, 0.004), None);
    }

    #[test]
    fn test_content_width_matches_manual_layout() {
        assert_eq!(content_width(0), 16.0);
        assert_eq!(content_width(1), 112.0);
        assert_eq!(content_width(3), 3.0 * 96.0 + 2.0 * 6.0 + 16.0);
    }

    #[test]
    fn test_item_left_walks_by_thumb_plus_gap() {
        assert_eq!(item_left(0), 8.0);
        assert_eq!(item_left(1), 8.0 + 102.0);
    }

    #[test]
    fn test_ensure_visible_offset_is_none_when_item_already_visible() {
        // 第 0 项在 [0, 400) 里 → 不动
        assert_eq!(ensure_visible_offset(0.0, 400.0, 1000.0, item_left(0), THUMB_W), None);
        // 窗口往右滚了一屏，第 4 项（左缘 8+4×102=416）仍在 [204, 604) 里 → 不动
        assert_eq!(ensure_visible_offset(204.0, 400.0, 1000.0, item_left(4), THUMB_W), None);
    }

    #[test]
    fn test_ensure_visible_offset_centers_and_clamps() {
        // 第 20 项在窗口右边之外 → 居中（内容坐标 8+20×102=2048，视口 400）
        let target = ensure_visible_offset(0.0, 400.0, 5000.0, item_left(20), THUMB_W).unwrap();
        assert_eq!(target, 2048.0 - (400.0 - 96.0) / 2.0);
        // 靠近末尾时被 max_offset 夹住
        assert_eq!(
            ensure_visible_offset(0.0, 400.0, 1000.0, item_left(30), THUMB_W),
            Some(1000.0)
        );
        // 在窗口左边之外 → 往回滚（不能是负数）
        assert_eq!(
            ensure_visible_offset(3000.0, 400.0, 5000.0, item_left(0), THUMB_W),
            Some(0.0)
        );
    }
}
