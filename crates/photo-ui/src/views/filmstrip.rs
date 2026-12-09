//! 胶片条组件（对应 §4.9 与 §9.6）。
//!
//! 预览态底部的横向照片缩略图带：
//! - 高度 80px，0.5px 顶发丝分隔线
//! - 缩略图项宽 96px，间距 6px，左内边距 8px（与 `model::filmstrip` 及冒烟回归一致）
//! - Zone A 校准中性画布底槽 + 激活态 2px 强调色描边 + 语义入选/淘汰圆点 + 堆叠（`R+J`/`×N`）角标
//! - 单击切图，右键上下文操作

use gpui_kit::base::{VirtualListScrollHandle, h_virtual_list};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::{
    Context, IntoElement, MouseButton, Role, TestSupportExt as _, Window, div, img, prelude::*, px,
};
use photo_config::StackMode;
use photo_domain::{CaptureMeta, Flag, ImageFormat};

use crate::model::filmstrip::{PAD, THUMB_W};
use crate::state::AppState;
use crate::theme::{BORDER_WIDTH, semantic_colors, viewing_canvas_style};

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
    let sync_key = (state.scan_generation, state.pipeline_version, active_idx);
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
        .border_t(BORDER_WIDTH)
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

/// 当照片属于多成员堆叠组时返回紧凑徽标（同画面多格式 `R+J` / 连拍 `×N`）。
fn stack_badge_for_item(state: &AppState, item_idx: usize) -> Option<String> {
    if state.app_config.stack_mode == StackMode::None {
        return None;
    }
    let group = state
        .stack_groups
        .iter()
        .find(|g| g.members.len() > 1 && g.members.contains(&item_idx))?;
    let mut has_raw = false;
    let mut has_non_raw = false;
    let mut same_stem = true;
    let first_stem = state
        .items
        .get(group.members[0])
        .map(|m| m.base_name.as_str())
        .unwrap_or("");
    for &m_idx in &group.members {
        if let Some(m) = state.items.get(m_idx) {
            if m.base_name != first_stem {
                same_stem = false;
            }
            if is_raw_meta(m) {
                has_raw = true;
            } else {
                has_non_raw = true;
            }
        }
    }
    if same_stem && has_raw && has_non_raw && group.members.len() == 2 {
        Some("R+J".to_string())
    } else {
        Some(format!("×{}", group.members.len()))
    }
}

fn is_raw_meta(meta: &CaptureMeta) -> bool {
    std::path::Path::new(&meta.primary_path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(ImageFormat::is_raw_extension)
}

fn render_thumb(
    state: &AppState,
    item_idx: usize,
    cx: &mut Context<AppState>,
) -> Option<gpui_kit::AnyElement> {
    let active_idx = state.primary_selected_index();
    let meta = state.items.get(item_idx)?;
    let is_active = Some(item_idx) == active_idx;
    let thumb_path = if meta.has_crop && meta.crop_hash != 0 {
        state
            .cropped_thumbs
            .get(&meta.primary_path)
            .filter(|(h, _, _)| *h == meta.crop_hash)
            .map(|(_, p, _)| p.clone())
    } else {
        None
    }
    .or_else(|| state.image_manager.ready_thumb_for_meta(meta));
    let stack_badge = stack_badge_for_item(state, item_idx);

    let theme = cx.theme();
    let sem = semantic_colors(cx);
    let canvas = viewing_canvas_style(state.app_config.viewing_background, cx);
    let primary = theme.primary;
    let primary_fg = theme.primary_foreground;
    let border_idle = theme.border.opacity(0.65);
    let mono = theme.mono_font_family.clone();
    let is_rejected = meta.flag == Some(Flag::Reject);
    let flag_dot_color = match meta.flag {
        Some(Flag::Pick) => Some(sem.pick),
        Some(Flag::Reject) => Some(sem.reject),
        None => None,
    };

    let badge_bg = gpui_kit::rgba(0x1214_13d4);
    let badge_border = gpui_kit::rgba(0xffff_ff2e);
    let badge_fg = gpui_kit::rgba(0xf2f4_f2ff);

    Some(
        div()
            .id(("filmstrip-thumb", item_idx))
            .w(px(THUMB_W))
            .h(px(72.))
            .flex_shrink_0()
            .rounded(px(2.))
            .overflow_hidden()
            .relative()
            .border(if is_active { px(2.) } else { BORDER_WIDTH })
            .border_color(if is_active { primary } else { border_idle })
            .hover(move |s| s.border_color(primary.opacity(0.75)))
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
            .child(
                div()
                    .w_full()
                    .h_full()
                    .bg(canvas.tile_well)
                    .when(is_rejected, |el| el.opacity(0.5))
                    .child(if let Some(path) = thumb_path {
                        img(path)
                            .when_some(state.thumb_image_cache.as_ref(), |el, c| el.image_cache(c))
                            .w_full()
                            .h_full()
                            .object_fit(gpui_kit::ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        div().w_full().h_full().bg(canvas.tile_well).into_any_element()
                    }),
            )
            // 左上角：堆叠语义角标（R+J / ×N）
            .when_some(stack_badge, |this, label| {
                this.child(
                    div()
                        .absolute()
                        .top(px(3.))
                        .left(px(3.))
                        .px_1()
                        .rounded(px(2.))
                        .bg(badge_bg)
                        .border(BORDER_WIDTH)
                        .border_color(badge_border)
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(badge_fg)
                        .child(label),
                )
            })
            // 右上角：语义入选/淘汰圆点
            .when_some(flag_dot_color, |this, color| {
                this.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .w(px(9.))
                        .h(px(9.))
                        .rounded_full()
                        .bg(color)
                        .border(BORDER_WIDTH)
                        .border_color(gpui_kit::rgba(0x1010_10c0)),
                )
            })
            // 左下角：「已调」微标（12px，避免压住主构图与右上旗标）
            .when(meta.has_adjustments, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom(px(3.))
                        .left(px(3.))
                        .px_1()
                        .rounded(px(2.))
                        .bg(primary)
                        .text_xs()
                        .text_color(primary_fg)
                        .child("已调"),
                )
            })
            .into_any_element(),
    )
}
