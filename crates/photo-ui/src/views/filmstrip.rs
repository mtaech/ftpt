//! 胶片条组件（对应 §4.9 与 §9.6）。
//!
//! 预览态底部的横向照片缩略图带：
//! - 高度 80px
//! - 缩略图项宽 96px，间距 6px
//! - 当前选中项带 2px accent 描边
//! - 单击切图，右键上下文操作

use gpui_kit::base::{VirtualListScrollHandle, h_virtual_list};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::{
    Context, IntoElement, MouseButton, Role, TestSupportExt as _, Window, div, img, prelude::*, px,
};

use crate::model::filmstrip::{PAD, THUMB_W};
use crate::state::AppState;

pub fn render_filmstrip(
    state: &AppState,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> impl IntoElement {
    let active_idx = state.primary_selected_index();
    let count = state.display_order.len();
    // 横向虚拟列表按派生管线缓存的栅格尺寸布局，只构造可见照片元素。

    // 切图（键盘 / 网格点击 / 统计跳转…）后把当前那张滚进可视区：用户报「切换到单张的
    // 时候底下的滚动条没有同步定位」。视口尺寸要等本帧布局完才有，所以真正的偏移放 defer 里做
    // （与筛选栏同步候选同一手法）；只在「扫描世代 / 主选中项」变化后做一次，手动拖动不会被打断。
    let sync_key = (state.scan_generation, active_idx);
    if state.filmstrip_synced.get() != Some(sync_key) {
        cx.defer_in(window, move |state, _window, cx| {
            if state.filmstrip_synced.get() == Some(sync_key) {
                return;
            }
            state.sync_filmstrip_to_active(sync_key);
            cx.notify();
        });
    }

    let handle = VirtualListScrollHandle::from(state.filmstrip_scroll.clone());
    let list = h_virtual_list(
        cx.entity(),
        "filmstrip-scroller",
        state.filmstrip_item_sizes.clone(),
        |state, range, _window, cx| {
            state.prioritize_filmstrip_thumbnails(range.clone());
            range
                .filter_map(|pos| {
                    let item_idx = *state.display_order.get(pos)?;
                    render_thumb(state, item_idx, cx)
                })
                .collect()
        },
    )
    .track_scroll(&handle)
    .px(px(PAD))
    .py_1()
    .size_full();

    div()
        .id("filmstrip-list")
        .role(Role::List)
        .aria_label(crate::model::filmstrip_label(count))
        .test_support()
        .relative()
        .w_full()
        .h(px(80.))
        .bg(cx.theme().sidebar)
        .border_t_1()
        .border_color(cx.theme().border)
        // 滚轮滚胶片条（§9.6）：**不需要 Shift**。胶片条只有横向可滚，而
        // `h_virtual_list` 内部 `lock_scroll_axis()` 把滚动轴锁死——普通滚轮只有纵向
        // 增量，纵向被丢掉，于是只有 Shift+滚轮（平台把纵向换成 delta.x）才动。
        // 这里在**外层容器**上接滚轮，把增量映射到横向（内部列表照旧处理 Shift/触控板
        // 的 delta.x，两个分支各自不重叠）。
        .on_scroll(
            cx.listener(|state, event: &gpui_kit::ScrollEvent, _window, cx| {
                // 平台只给 Lines 时按行折算（与预览滚轮缩放同一口径）
                const LINE_TO_PX: f32 = 50.0;
                let (delta_x, delta_y) = match event.delta {
                    gpui_kit::ScrollDelta::Lines(p) => (p.x * LINE_TO_PX, p.y * LINE_TO_PX),
                    gpui_kit::ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                };
                if state.scroll_filmstrip_by_wheel(delta_x, delta_y) {
                    cx.notify();
                }
            }),
        )
        .child(list)
        .child(Scrollbar::horizontal(&handle))
}

fn render_thumb(
    state: &AppState,
    item_idx: usize,
    cx: &mut Context<AppState>,
) -> Option<gpui_kit::AnyElement> {
    let active_idx = state.primary_selected_index();
    let meta = state.items.get(item_idx)?;
    let is_active = Some(item_idx) == active_idx;
    let thumb_path = state.image_manager.ready_thumb_for_meta(meta);

    Some(
        div()
            .id(("filmstrip-thumb", item_idx))
            .w(px(THUMB_W))
            .h(px(72.))
            .flex_shrink_0()
            .rounded(px(2.))
            .overflow_hidden()
            .relative()
            .border_2()
            .border_color(if is_active {
                cx.theme().primary
            } else {
                cx.theme().border.opacity(0.6)
            })
            .hover(|s| s.border_color(cx.theme().primary.opacity(0.7)))
            .cursor_pointer()
            .on_click(cx.listener(move |state, _event, _window, cx| {
                state.select_single(item_idx);
                cx.notify();
            }))
            // 右键菜单（§13.4）：与网格同一套
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(
                    move |state, event: &gpui_kit::MouseDownEvent, _window, cx| {
                        // 命中项已在选中集里 → 保留整批多选，只把主选中移到它身上
                        state.focus_selection_on(item_idx);
                        let path = state
                            .items
                            .get(item_idx)
                            .map(|m| m.primary_path.clone())
                            .unwrap_or_default();
                        state.open_photo_context_menu(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            path,
                            cx,
                        );
                    },
                ),
            )
            // 无障碍（§13.4）：胶片条是 List，每一项是 ListItem（带文件名与当前态）。
            // 名字由 model::a11y 的纯函数拼，视图里不拼字符串。
            .role(Role::ListItem)
            .aria_label(crate::model::filmstrip_item_label(
                &meta.display_name(),
                is_active,
                meta.has_adjustments,
            ))
            .aria_selected(is_active)
            .test_support()
            .child(div().w_full().h_full().bg(cx.theme().background).child(
                if let Some(path) = thumb_path {
                    img(path)
                        .when_some(state.thumb_image_cache.as_ref(), |el, c| el.image_cache(c))
                        .w_full()
                        .h_full()
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .h_full()
                        .bg(cx.theme().muted)
                        .into_any_element()
                },
            ))
            // 右上角：「已调整」小徽标（96×72 里只放一个词，避免压住缩略图主体）
            .when(meta.has_adjustments, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_1()
                        .right_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(2.))
                        .bg(cx.theme().primary)
                        .text_xs()
                        .text_color(cx.theme().primary_foreground)
                        .child("调整"),
                )
            })
            .into_any_element(),
    )
}
