//! 「快速识图」独立模态弹窗（纯内存临时识别：粘贴剪贴板 / 拖放 / 选本地单张图片）。
//!
//! 视觉与交互规范：
//! - 全界面 `0.5px` (`BORDER_WIDTH`) 发丝线、`cx.theme()` 令牌、最小 `12px` 字号、零中点 `·`
//! - 左侧 Zone A 中性画布舞台 + `fit_in_rect` 严格等比定宽定高 + 多主体检测框 + 手动拉框重认
//! - 右侧结果面板：多主体切换、相似度/间隔、分类层级、一键复制物种名、Top-5 候选（可点复制）
//! - 底部会话临时历史条（最多 16 条，横向滚动，关窗不清空、退出应用即销毁）

use std::path::PathBuf;

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::select::Select;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, FocusTrapElement as _, Icon, Sizable as _,
    StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, CursorStyle, ImageSource, IntoElement, MouseButton, Render, Role,
    SharedString, Window, div, img, prelude::*, px,
};
use photo_domain::{RecognitionFailureStage, SubjectRecognition, SubjectSource, gap_to_runner_up};
use photo_recognize::ClassifierMode;

use crate::actions::{
    Escape, PasteQuickIdentify, QuickIdentifyCenterSubject, QuickIdentifyPickFile,
    QuickIdentifyToggleBbox, QuickIdentifyZoomIn, QuickIdentifyZoomOut, QuickIdentifyZoomReset,
};
use crate::model::preview_math::{
    clamp_pan_axis, effective_zoom, preview_center_offset, preview_fit, region_bbox_from_drag,
    wheel_scroll_pan,
};
use crate::model::quick_identify::{
    QuickIdentifySource, format_all_subjects_copy_text, format_species_copy_text,
    hit_test_quick_subject,
};
use crate::state::engine_ops::{
    copy_text_to_system_clipboard, handle_quick_identify_drop, identify_file_in_quick_identify,
    paste_quick_identify, re_recognize_active, recognize_manual_region,
};
use crate::state::folder_picker::pick_image_file_async;
use crate::state::quick_identify_session::{
    QuickIdentifyEntry, QuickIdentifySession, classifier_mode_label,
};
use crate::theme::{BORDER_WIDTH, is_dark, semantic_colors, viewing_canvas_style};
use crate::views::dialogs::import_dialog::fit_in_rect;
use crate::views::scroll_area::{scroll_area_h, scroll_area_v};

const HISTORY_CARD_W: f32 = 176.0;
const HISTORY_CARD_GAP: f32 = 8.0;
const HISTORY_PAD_X: f32 = 12.0;

fn trigger_pick_file(window: &mut Window, cx: &mut Context<QuickIdentifySession>) {
    pick_image_file_async(
        window,
        cx,
        |session, _window, cx, path: PathBuf| {
            identify_file_in_quick_identify(
                session,
                path.clone(),
                QuickIdentifySource::LocalFile(path),
                cx,
            );
        },
        |session, cx, msg| {
            session.update(cx, |s, cx| {
                s.notice = Some((format!("打开图片选择框失败：{msg}"), true));
                cx.notify();
            });
        },
    );
}

fn copy_text_with_feedback(s: &mut QuickIdentifySession, text: String, label: &str) {
    if text.is_empty() {
        return;
    }
    match copy_text_to_system_clipboard(&text) {
        Ok(()) => s.notice = Some((format!("已复制{label}：{text}"), false)),
        Err(err) => s.notice = Some((format!("复制失败：{err}"), true)),
    }
}

impl Render for QuickIdentifySession {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.flush_dropped_images(window, cx);

        let theme = cx.theme();
        let popover = theme.popover;
        let border = theme.border;
        let radius_lg = theme.radius_lg;
        let overlay = theme.overlay;

        div()
            .id("quick-identify-modal-overlay")
            .test_support()
            .occlude()
            .absolute()
            .inset_0()
            .p_4()
            .bg(overlay)
            .flex()
            .items_center()
            .justify_center()
            .on_drop::<gpui_kit::ExternalPaths>(cx.listener(
                |s, paths: &gpui_kit::ExternalPaths, window, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    let Some(app) = s.parent.upgrade() else {
                        return;
                    };
                    window.defer(cx, move |window, cx| {
                        handle_quick_identify_drop(app, dropped, window, cx);
                    });
                },
            ))
            .child(
                v_flex()
                    .id("quick-identify-workspace")
                    .role(Role::Dialog)
                    .aria_label("快速识图")
                    .test_support()
                    .w_full()
                    .max_w(px(1160.))
                    .h_full()
                    .max_h(px(780.))
                    .min_h_0()
                    .bg(popover)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .rounded(radius_lg)
                    .shadow(crate::theme::overlay_shadow())
                    .overflow_hidden()
                    .key_context("QuickIdentifyDialog")
                    .focus_trap("quick-identify-workspace", &self.dialog_focus)
                    .track_focus(&self.dialog_focus)
                    .on_action(cx.listener(|s, _: &Escape, window, cx| {
                        s.handle_escape(window, cx);
                    }))
                    .on_action(cx.listener(
                        |s, _: &gpui_kit::component::input::Escape, window, cx| {
                            s.handle_escape(window, cx);
                        },
                    ))
                    .on_action(cx.listener(|s, _: &PasteQuickIdentify, window, cx| {
                        let Some(app) = s.parent.upgrade() else {
                            return;
                        };
                        window.defer(cx, move |window, cx| {
                            paste_quick_identify(app, window, cx, false);
                        });
                    }))
                    .on_action(cx.listener(|_s, _: &QuickIdentifyPickFile, window, cx| {
                        trigger_pick_file(window, cx);
                    }))
                    .on_action(cx.listener(|s, _: &QuickIdentifyToggleBbox, _window, cx| {
                        s.show_bbox = !s.show_bbox;
                        cx.notify();
                    }))
                    .on_action(cx.listener(|s, _: &QuickIdentifyZoomIn, _window, cx| {
                        if s.zoom_by_factor(1.25) {
                            cx.notify();
                        }
                    }))
                    .on_action(cx.listener(|s, _: &QuickIdentifyZoomOut, _window, cx| {
                        if s.zoom_by_factor(1.0 / 1.25) {
                            cx.notify();
                        }
                    }))
                    .on_action(cx.listener(|s, _: &QuickIdentifyZoomReset, _window, cx| {
                        s.reset_view();
                        cx.notify();
                    }))
                    .on_action(cx.listener(|s, _: &QuickIdentifyCenterSubject, _window, cx| {
                        s.center_on_active_subject();
                        cx.notify();
                    }))
                    .child(self.render_header(cx))
                    .child(
                        h_flex()
                            .items_stretch()
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_stage(cx))
                            .child(self.render_result_panel(cx)),
                    )
                    .when(!self.entries.is_empty(), |el| {
                        el.child(self.render_history_strip(cx))
                    }),
            )
    }
}

impl QuickIdentifySession {
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let sidebar = theme.sidebar;
        let radius = theme.radius;

        h_flex()
            .w_full()
            .h(px(44.))
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .px_4()
            .gap_3()
            .bg(sidebar)
            .border_b(BORDER_WIDTH)
            .border_color(border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::Scan).size(px(15.)).text_color(theme.primary))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(fg)
                            .child("快速识图"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded(radius)
                            .bg(theme.secondary)
                            .border(BORDER_WIDTH)
                            .border_color(border)
                            .text_xs()
                            .text_color(muted)
                            .child("临时识别"),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .id("quick-id-model-label")
                            .text_xs()
                            .text_color(muted)
                            .tooltip(|w, cx| {
                                Tooltip::new("选择识别模型：自动（鸟类优先 BirdTrace / 非鸟 BioCLIP 2）、BirdTrace（专职鸟类）或 BioCLIP 2（全物种）")
                                    .build(w, cx)
                            })
                            .child("模型"),
                    )
                    .child(self.render_classifier_segmented(cx))
                    .child(div().w(BORDER_WIDTH).h(px(14.)).mx_0p5().bg(border))
                    .child(
                        div()
                            .id("quick-id-region-label")
                            .text_xs()
                            .text_color(muted)
                            .tooltip(|w, cx| {
                                Tooltip::new("仅临时切换本次快速识图的候选地区，不会改动全局默认地区设置")
                                    .build(w, cx)
                            })
                            .child("地区"),
                    )
                    .child(
                        div().w(px(124.)).child(
                            Select::new(&self.region_select)
                                .small()
                                .search_placeholder("搜索省份...")
                                .placeholder("全国")
                                .menu_max_h(px(280.)),
                        ),
                    )
                    .child(div().w(BORDER_WIDTH).h(px(14.)).mx_0p5().bg(border))
                    .child(
                        Button::new("quick-id-paste")
                            .secondary()
                            .small()
                            .icon(IconName::ClipboardPaste)
                            .label("粘贴")
                            .tooltip("粘贴剪贴板图片或文件 (Ctrl+V)")
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(PasteQuickIdentify), cx);
                            }),
                    )
                    .child(
                        Button::new("quick-id-pick-file")
                            .secondary()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label("选择图片")
                            .tooltip("选择本地单张图片识别 (Ctrl+O)")
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(QuickIdentifyPickFile), cx);
                            }),
                    )
                    .child(
                        Button::new("quick-id-close")
                            .ghost()
                            .small()
                            .icon(IconName::Close)
                            .tooltip("关闭 (Esc)")
                            .on_click(cx.listener(|s, _, window, cx| {
                                s.close_dialog(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_classifier_segmented(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let radius = theme.radius;
        let dark = is_dark(cx);

        let items = [
            (
                "quick-id-model-auto",
                ClassifierMode::Auto,
                "自动",
                true,
                "智能分流：鸟类优先 BirdTrace 精认，非鸟走 BioCLIP 2",
            ),
            (
                "quick-id-model-birdtrace",
                ClassifierMode::BirdTraceOnly,
                "BirdTrace",
                self.birdtrace_available,
                if self.birdtrace_available {
                    "强制使用 BirdTrace 专职鸟类模型（10,480 种）"
                } else {
                    "未检测到 models/birdtrace.onnx 或 birdtrace_map.json"
                },
            ),
            (
                "quick-id-model-bioclip",
                ClassifierMode::BioClipOnly,
                "BioCLIP 2",
                true,
                "强制使用 BioCLIP 2 全物种零样本模型",
            ),
        ];

        h_flex()
            .flex_shrink_0()
            .items_center()
            .p(px(2.))
            .gap(px(2.))
            .rounded(radius)
            .bg(theme.tab_bar)
            .border(BORDER_WIDTH)
            .border_color(border)
            .children(items.into_iter().map(|(id, mode, label, enabled, tip)| {
                let active = self.classifier_mode == mode;
                let bg = if active {
                    primary.opacity(if dark { 0.22 } else { 0.14 })
                } else {
                    gpui_kit::rgba(0x0000_0000).into()
                };
                let item_border = if active {
                    primary
                } else {
                    gpui_kit::rgba(0x0000_0000).into()
                };
                let text_col = if !enabled {
                    muted.opacity(0.45)
                } else if active {
                    primary
                } else {
                    fg
                };
                let hover_bg = theme.accent;

                div()
                    .id(id)
                    .h(px(22.))
                    .px_2()
                    .rounded(radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(bg)
                    .border(BORDER_WIDTH)
                    .border_color(item_border)
                    .text_xs()
                    .when(active, |el| el.font_semibold())
                    .text_color(text_col)
                    .when(enabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.set_classifier_mode(mode, cx);
                            }))
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    .child(label)
            }))
            .into_any_element()
    }

    fn render_stage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let viewing_bg = self
            .parent
            .upgrade()
            .map(|app| app.read(cx).app_config.viewing_background)
            .unwrap_or_default();
        let canvas = viewing_canvas_style(viewing_bg, cx);
        let sem = semantic_colors(cx);
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let radius = theme.radius;
        let radius_lg = theme.radius_lg;
        let dark = is_dark(cx);

        let Some(entry) = self.active_entry().cloned() else {
            return v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(canvas.bg)
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(420.))
                        .p_6()
                        .gap_4()
                        .items_center()
                        .rounded(radius_lg)
                        .bg(theme.sidebar)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .child(
                            Icon::new(IconName::Image)
                                .size(px(28.))
                                .text_color(muted),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child("随手识鸟"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .text_center()
                                        .child("按 Ctrl+V 粘贴微信/浏览器截图，直接拖入图片，或选择本地单张图片"),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("quick-id-empty-paste")
                                        .primary()
                                        .small()
                                        .icon(IconName::ClipboardPaste)
                                        .label("从剪贴板粘贴")
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(
                                                Box::new(PasteQuickIdentify),
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    Button::new("quick-id-empty-pick")
                                        .secondary()
                                        .small()
                                        .icon(IconName::FolderOpen)
                                        .label("选择本地图片…")
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(
                                                Box::new(QuickIdentifyPickFile),
                                                cx,
                                            );
                                        }),
                                ),
                        ),
                )
                .into_any_element();
        };

        let container = self.stage_viewport_size.unwrap_or((760.0, 560.0));
        let natural = (f64::from(entry.orig_dims.0), f64::from(entry.orig_dims.1));
        let fit = preview_fit(container, natural);
        let eff_zoom = effective_zoom(self.zoom, fit);
        let scale = fit * eff_zoom;
        let disp_w = (natural.0 * scale).max(1.0);
        let disp_h = (natural.1 * scale).max(1.0);
        let clamped_pan_x = clamp_pan_axis(disp_w, container.0, self.pan.0);
        let clamped_pan_y = clamp_pan_axis(disp_h, container.1, self.pan.1);
        let offset_x = preview_center_offset(disp_w, container.0) + clamped_pan_x;
        let offset_y = preview_center_offset(disp_h, container.1) + clamped_pan_y;
        let is_fit = (self.zoom - 1.0).abs() < 1e-3;
        let can_pan = disp_w > container.0 + 0.5 || disp_h > container.1 + 0.5;
        let is_panning = self.pan_drag_start.is_some();
        let zoom_pct = (eff_zoom * 100.0).round() as u32;
        let zoom_label = if is_fit {
            "适应".to_string()
        } else {
            format!("{zoom_pct}%")
        };

        let session_entity = cx.entity().clone();
        let img_rect_entity = session_entity.clone();
        let entry_id = entry.id;
        let active_sub_idx = entry.active_subject().map(|s| s.index);
        let subjects = entry
            .recognition
            .as_ref()
            .map(|r| r.subjects.clone())
            .unwrap_or_default();
        let subjects_for_up = subjects.clone();
        let has_subject_box = entry.active_subject().is_some();
        let show_bbox = self.show_bbox;
        let is_crosshair =
            self.region_select_mode || self.region_shift_held || self.region_drag_start.is_some();

        let drag_preview_bbox = self
            .region_drag_start
            .zip(self.region_drag_current)
            .zip(self.image_screen_rect)
            .and_then(|((start, end), rect)| region_bbox_from_drag(start, end, rect))
            .or(self.region_bbox_pending);

        let region_label = if entry.region_used.is_empty() {
            "全国".to_string()
        } else {
            entry.region_used.clone()
        };
        let loading_text = match self.classifier_mode {
            ClassifierMode::Auto => "自动：正在智能分流 BirdTrace / BioCLIP 2…",
            ClassifierMode::BirdTraceOnly => "正在用 BirdTrace 专职鸟类模型识别…",
            ClassifierMode::BioClipOnly => "正在用 BioCLIP 2 全物种模型识别…",
        };

        let bbox_btn_bg = if show_bbox {
            primary.opacity(if dark { 0.22 } else { 0.14 })
        } else {
            theme.secondary
        };
        let bbox_btn_fg = if show_bbox { primary } else { fg };
        let bbox_btn_border = if show_bbox { primary } else { border };

        let region_btn_bg = if self.region_select_mode {
            primary.opacity(if dark { 0.22 } else { 0.14 })
        } else {
            theme.secondary
        };
        let region_btn_fg = if self.region_select_mode { primary } else { fg };
        let region_btn_border = if self.region_select_mode { primary } else { border };

        // 大框先画、小框后画，当前选中主体压在最上层
        let mut bbox_order: Vec<usize> = (0..subjects.len()).collect();
        bbox_order.sort_by(|&a, &b| {
            let sa = &subjects[a];
            let sb = &subjects[b];
            let sel_a = active_sub_idx == Some(sa.index);
            let sel_b = active_sub_idx == Some(sb.index);
            sel_a
                .cmp(&sel_b)
                .then_with(|| {
                    sb.bbox
                        .area()
                        .partial_cmp(&sa.bbox.area())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| sa.index.cmp(&sb.index))
        });

        let popover_bg = theme.popover.opacity(0.94);
        let primary_fg = theme.primary_foreground;

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(canvas.bg)
            .overflow_hidden()
            .child(
                div()
                    .id("quick-identify-stage")
                    .test_support()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .cursor(if is_panning {
                        CursorStyle::ClosedHand
                    } else if is_crosshair {
                        CursorStyle::Crosshair
                    } else if can_pan {
                        CursorStyle::OpenHand
                    } else {
                        CursorStyle::Arrow
                    })
                    .on_prepaint({
                        let session_entity = session_entity.clone();
                        move |bounds, _window, cx| {
                            let w = f32::from(bounds.size.width) as f64;
                            let h = f32::from(bounds.size.height) as f64;
                            if w <= 20.0 || h <= 20.0 {
                                return;
                            }
                            session_entity.update(cx, |s, cx| {
                                let vp_changed = match s.stage_viewport_size {
                                    Some((cw, ch)) => (cw - w).abs() >= 1.0 || (ch - h).abs() >= 1.0,
                                    None => true,
                                };
                                if vp_changed {
                                    s.stage_viewport_size = Some((w, h));
                                    cx.notify();
                                }
                            });
                        }
                    })
                    .on_scroll(cx.listener(|s, event: &gpui_kit::ScrollEvent, _window, cx| {
                        const LINE_TO_PX: f64 = 50.0;
                        let (dx, dy) = match event.delta {
                            gpui_kit::ScrollDelta::Lines(p) => (f64::from(p.x) * LINE_TO_PX, f64::from(p.y) * LINE_TO_PX),
                            gpui_kit::ScrollDelta::Pixels(p) => (f64::from(p.x), f64::from(p.y)),
                        };
                        if dx.abs() < 0.01 && dy.abs() < 0.01 {
                            return;
                        }
                        if dx.abs() > dy.abs() {
                            if let (Some(rect), Some(vp)) = (s.image_screen_rect, s.stage_viewport_size)
                                && let Some(next_pan) = wheel_scroll_pan(
                                    (rect.2, rect.3),
                                    vp,
                                    s.pan,
                                    (dx, dy),
                                    event.modifiers.shift,
                                )
                            {
                                s.pan = next_pan;
                                cx.notify();
                            }
                            return;
                        }
                        let cursor = (
                            f32::from(event.position.x) as f64,
                            f32::from(event.position.y) as f64,
                        );
                        if s.zoom_at_cursor(dy, cursor) {
                            cx.notify();
                        }
                    }))
                    .on_modifiers_changed(cx.listener(
                        |s, event: &gpui_kit::ModifiersChangedEvent, _window, cx| {
                            if s.region_shift_held != event.modifiers.shift {
                                s.region_shift_held = event.modifiers.shift;
                                cx.notify();
                            }
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, event: &gpui_kit::MouseDownEvent, window, cx| {
                            s.dialog_focus.focus(window, cx);
                            let px_pos = (
                                f32::from(event.position.x) as f64,
                                f32::from(event.position.y) as f64,
                            );
                            if event.click_count == 2 {
                                s.click_down_pos = None;
                                s.pan_drag_start = None;
                                s.toggle_double_click_zoom();
                                cx.notify();
                                return;
                            }
                            if s.region_select_mode || event.modifiers.shift {
                                s.click_down_pos = None;
                                s.pan_drag_start = None;
                                s.region_drag_start = Some(px_pos);
                                s.region_drag_current = Some(px_pos);
                                s.region_bbox_pending = None;
                                cx.notify();
                                return;
                            }
                            s.click_down_pos = Some(px_pos);
                            if can_pan {
                                s.pan_drag_start = Some(px_pos);
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(move |s, event: &gpui_kit::MouseMoveEvent, _window, cx| {
                        let cur = (
                            f32::from(event.position.x) as f64,
                            f32::from(event.position.y) as f64,
                        );
                        if s.region_drag_start.is_some() {
                            s.region_drag_current = Some(cur);
                            cx.notify();
                            return;
                        }
                        if let Some(prev) = s.pan_drag_start {
                            let dx = cur.0 - prev.0;
                            let dy = cur.1 - prev.1;
                            if let Some((down_x, down_y)) = s.click_down_pos
                                && (cur.0 - down_x).hypot(cur.1 - down_y) > 5.0
                            {
                                s.click_down_pos = None;
                            }
                            if dx.abs() > 0.0 || dy.abs() > 0.0 {
                                s.pan = (
                                    clamp_pan_axis(disp_w, container.0, s.pan.0 + dx),
                                    clamp_pan_axis(disp_h, container.1, s.pan.1 + dy),
                                );
                                s.pan_drag_start = Some(cur);
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |s, event: &gpui_kit::MouseUpEvent, _window, cx| {
                            s.pan_drag_start = None;
                            if let Some(start) = s.region_drag_start.take() {
                                s.region_drag_current = None;
                                let end = (
                                    f32::from(event.position.x) as f64,
                                    f32::from(event.position.y) as f64,
                                );
                                let bbox = s
                                    .image_screen_rect
                                    .and_then(|rect| region_bbox_from_drag(start, end, rect))
                                    .filter(|b| (b.x2 - b.x1) * (b.y2 - b.y1) >= 0.0004);
                                if let Some(bbox) = bbox {
                                    s.region_bbox_pending = Some(bbox);
                                    cx.spawn(async move |weak, async_cx| {
                                        let _ = async_cx.update(|cx| {
                                            if let Some(session) = weak.upgrade() {
                                                recognize_manual_region(session, entry_id, bbox, cx);
                                            }
                                        });
                                    })
                                    .detach();
                                } else {
                                    s.notice = Some(("框选区域过小，请拖拽更大的范围".to_string(), false));
                                }
                                cx.notify();
                                return;
                            }
                            if let Some(down_pos) = s.click_down_pos.take() {
                                let up_pos = (
                                    f32::from(event.position.x) as f64,
                                    f32::from(event.position.y) as f64,
                                );
                                if (up_pos.0 - down_pos.0).hypot(up_pos.1 - down_pos.1) <= 5.0
                                    && s.show_bbox
                                    && let Some((rx, ry, rw, rh)) = s.image_screen_rect
                                    && rw > 0.0
                                    && rh > 0.0
                                {
                                    let nx = ((up_pos.0 - rx) / rw) as f32;
                                    let ny = ((up_pos.1 - ry) / rh) as f32;
                                    if let Some(hit_idx) = hit_test_quick_subject(&subjects_for_up, nx, ny)
                                        && let Some(cur) = s.active_entry_mut()
                                    {
                                        cur.selected_subject_index = Some(hit_idx);
                                    }
                                }
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|s, _event: &gpui_kit::MouseDownEvent, _window, cx| {
                            s.pan_drag_start = None;
                            if s.region_drag_start.is_some() || s.region_bbox_pending.is_some() {
                                s.region_drag_start = None;
                                s.region_drag_current = None;
                                s.region_bbox_pending = None;
                                s.notice = Some(("已取消当前框选".to_string(), false));
                                cx.notify();
                            } else if s.region_select_mode {
                                s.region_select_mode = false;
                                s.notice = Some(("已退出手动框选模式".to_string(), false));
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .id("quick-identify-image-box")
                            .absolute()
                            .left(px(offset_x as f32))
                            .top(px(offset_y as f32))
                            .w(px(disp_w as f32))
                            .h(px(disp_h as f32))
                            .bg(canvas.tile_well)
                            .on_prepaint(move |bounds, _window, cx| {
                                let rect = (
                                    f32::from(bounds.origin.x) as f64,
                                    f32::from(bounds.origin.y) as f64,
                                    f32::from(bounds.size.width) as f64,
                                    f32::from(bounds.size.height) as f64,
                                );
                                img_rect_entity.update(cx, |s, _cx| {
                                    s.image_screen_rect = Some(rect);
                                });
                            })
                            .child(
                                img(ImageSource::Render(entry.preview_image.clone()))
                                    .w_full()
                                    .h_full()
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            )
                            // 主体检测框叠层（外置标签不遮挡框内鸟体）
                            .when(show_bbox, |el| {
                                el.children(bbox_order.iter().map(|&pos| {
                                    let sub = &subjects[pos];
                                    render_stage_bbox(
                                        sub,
                                        active_sub_idx == Some(sub.index),
                                        disp_w as f32,
                                        disp_h as f32,
                                        &sem,
                                        popover_bg,
                                        fg,
                                        primary_fg,
                                    )
                                }))
                            })
                            // 手动拉框拖拽叠加层
                            .when_some(drag_preview_bbox, |el, bbox| {
                                let bx = bbox.x1.clamp(0.0, 1.0) * disp_w as f32;
                                let by = bbox.y1.clamp(0.0, 1.0) * disp_h as f32;
                                let bw = ((bbox.x2 - bbox.x1).clamp(0.0, 1.0) * disp_w as f32).max(2.0);
                                let bh = ((bbox.y2 - bbox.y1).clamp(0.0, 1.0) * disp_h as f32).max(2.0);
                                el.child(
                                    div()
                                        .absolute()
                                        .left(px(bx))
                                        .top(px(by))
                                        .w(px(bw))
                                        .h(px(bh))
                                        .border(px(2.0))
                                        .border_color(sem.bbox_selected)
                                        .bg(sem.bbox_selected.opacity(0.14)),
                                )
                            }),
                    )
                    .when(entry.recognizing, |el| {
                        el.child(
                            h_flex()
                                .absolute()
                                .top_3()
                                .left_3()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .rounded(radius)
                                .bg(theme.popover.opacity(0.92))
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .child(
                                    Icon::new(IconName::Sparkles)
                                        .size(px(12.))
                                        .text_color(primary),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(fg)
                                        .child(loading_text),
                                ),
                        )
                    }),
            )
            // 底部舞台工具条（34px）
            .child(
                h_flex()
                    .w_full()
                    .h(px(34.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .gap_2()
                    .bg(theme.sidebar)
                    .border_t(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(radius)
                                    .bg(theme.secondary)
                                    .border(BORDER_WIDTH)
                                    .border_color(border)
                                    .text_xs()
                                    .text_color(fg)
                                    .child(entry.source.badge_label()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(fg)
                                    .child(entry.display_name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{}x{}", entry.orig_dims.0, entry.orig_dims.1)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("地区 {region_label}")),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("quick-id-zoom-out")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Minus)
                                    .tooltip("缩小 (-)")
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(QuickIdentifyZoomOut), cx);
                                    }),
                            )
                            .child(
                                Button::new("quick-id-zoom-reset")
                                    .ghost()
                                    .xsmall()
                                    .label(zoom_label)
                                    .tooltip("复位适应窗口 (0；双击画布切换 1:1)")
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(QuickIdentifyZoomReset), cx);
                                    }),
                            )
                            .child(
                                Button::new("quick-id-zoom-in")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .tooltip("放大 (=)")
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(QuickIdentifyZoomIn), cx);
                                    }),
                            )
                            .child(
                                Button::new("quick-id-center-subject")
                                    .secondary()
                                    .xsmall()
                                    .icon(IconName::Crosshair)
                                    .label("聚焦")
                                    .disabled(!has_subject_box)
                                    .tooltip("放大居中当前主体 (Z)")
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(
                                            Box::new(QuickIdentifyCenterSubject),
                                            cx,
                                        );
                                    }),
                            )
                            .child(div().w(BORDER_WIDTH).h(px(14.)).mx_0p5().bg(border))
                            .child(
                                h_flex()
                                    .id("quick-id-toggle-bbox")
                                    .h(px(24.))
                                    .px_2()
                                    .rounded(radius)
                                    .bg(bbox_btn_bg)
                                    .border(BORDER_WIDTH)
                                    .border_color(bbox_btn_border)
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .tooltip(|w, cx| Tooltip::new("切换主体检测框 (V)").build(w, cx))
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(QuickIdentifyToggleBbox), cx);
                                    })
                                    .child(
                                        Icon::new(IconName::Scan)
                                            .size(px(12.))
                                            .text_color(bbox_btn_fg),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(bbox_btn_fg)
                                            .child("检测框"),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .id("quick-id-toggle-region")
                                    .h(px(24.))
                                    .px_2()
                                    .rounded(radius)
                                    .bg(region_btn_bg)
                                    .border(BORDER_WIDTH)
                                    .border_color(region_btn_border)
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .tooltip(|w, cx| {
                                        Tooltip::new("开启后可在画布拖拽框选单只鸟重新识别（也可按住 Shift 拖拽）")
                                            .build(w, cx)
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.region_select_mode = !s.region_select_mode;
                                        s.notice = Some((
                                            if s.region_select_mode {
                                                "已在画布开启手动框选：请按住左键拖拽目标鸟体"
                                            } else {
                                                "已退出手动框选模式"
                                            }
                                            .to_string(),
                                            false,
                                        ));
                                        cx.notify();
                                    }))
                                    .child(
                                        Icon::new(IconName::SquareDashed)
                                            .size(px(12.))
                                            .text_color(region_btn_fg),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(region_btn_fg)
                                            .child("手动框选"),
                                    ),
                            )
                            .child(
                                Button::new("quick-id-re-recognize")
                                    .secondary()
                                    .xsmall()
                                    .icon(IconName::RefreshCw)
                                    .label("重认")
                                    .disabled(entry.recognizing)
                                    .tooltip("按当前临时地区重新自动识别")
                                    .on_click(cx.listener(|_s, _, _, cx| {
                                        let session = cx.entity().clone();
                                        cx.spawn(async move |_, async_cx| {
                                            let _ = async_cx.update(|cx| {
                                                re_recognize_active(session, cx);
                                            });
                                        })
                                        .detach();
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_result_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let sem = semantic_colors(cx);
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let sidebar = theme.sidebar;
        let primary = theme.primary;
        let radius = theme.radius;

        let mut content = v_flex().w_full().p_3().gap_3();

        if let Some((msg, is_err)) = self.notice.as_ref() {
            let tone_color = if *is_err { sem.reject } else { primary };
            content = content.child(
                div()
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded(radius)
                    .bg(tone_color.opacity(0.10))
                    .border(BORDER_WIDTH)
                    .border_color(tone_color.opacity(0.4))
                    .text_xs()
                    .text_color(tone_color)
                    .child(msg.clone()),
            );
        }

        let Some(entry) = self.active_entry() else {
            content = content.child(
                v_flex()
                    .py_8()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("载入图片后将在此显示物种识别结论与 Top-5 候选"),
                    ),
            );
            return v_flex()
                .w(px(330.))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(sidebar)
                .border_l(BORDER_WIDTH)
                .border_color(border)
                .child(
                    scroll_area_v("quick-identify-result-scroll", &self.result_scroll, content)
                        .w_full()
                        .flex_1()
                        .min_h_0(),
                )
                .into_any_element();
        };

        if entry.recognizing {
            let model_hint = match self.classifier_mode {
                ClassifierMode::Auto => "自动：检测主体并智能分流 BirdTrace / BioCLIP 2",
                ClassifierMode::BirdTraceOnly => "正在使用 BirdTrace 专职鸟类模型识别",
                ClassifierMode::BioClipOnly => "正在使用 BioCLIP 2 全物种模型识别",
            };
            content = content.child(
                v_flex()
                    .p_3()
                    .gap_1p5()
                    .rounded(radius)
                    .bg(theme.background)
                    .border(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(fg)
                            .child("正在识别物种…"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(model_hint),
                    ),
            );
        } else if let Some(err) = entry.error.as_ref() {
            content = content.child(
                v_flex()
                    .p_3()
                    .gap_1p5()
                    .rounded(radius)
                    .bg(sem.reject.opacity(0.10))
                    .border(BORDER_WIDTH)
                    .border_color(sem.reject.opacity(0.4))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(sem.reject)
                            .child("识别异常"),
                    )
                    .child(div().text_xs().text_color(fg).child(err.clone())),
            );
        } else if let Some(rec) = entry.recognition.as_ref() {
            content = self.render_recognition_details(content, entry, rec, cx);
        }

        v_flex()
            .w(px(330.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .bg(sidebar)
            .border_l(BORDER_WIDTH)
            .border_color(border)
            .child(
                scroll_area_v("quick-identify-result-scroll", &self.result_scroll, content)
                    .w_full()
                    .flex_1()
                    .min_h_0(),
            )
            .into_any_element()
    }

    fn render_recognition_details(
        &self,
        mut content: gpui_kit::Div,
        entry: &QuickIdentifyEntry,
        rec: &photo_domain::Recognition,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let theme = cx.theme();
        let sem = semantic_colors(cx);
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let radius = theme.radius;
        let mono = theme.mono_font_family.clone();

        // 1. 多主体切换条
        if rec.subjects.len() > 1 {
            let active_idx = entry.active_subject().map(|s| s.index);
            let mut chips = h_flex().w_full().flex_wrap().gap_1();
            for sub in &rec.subjects {
                let idx = sub.index;
                let selected = active_idx == Some(idx);
                let name = sub
                    .taxon
                    .as_ref()
                    .map(|t| t.display_name())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "未检出".to_string());
                let manual_tag = if sub.source == SubjectSource::ManualRegion {
                    " 手动"
                } else {
                    ""
                };
                let chip_bg = if selected {
                    primary.opacity(0.16)
                } else {
                    theme.background
                };
                let chip_border = if selected { primary } else { border };
                let chip_fg = if selected { primary } else { fg };
                chips = chips.child(
                    div()
                        .id(SharedString::from(format!("quick-id-sub-{idx}")))
                        .px_2()
                        .py_0p5()
                        .rounded(radius)
                        .bg(chip_bg)
                        .border(BORDER_WIDTH)
                        .border_color(chip_border)
                        .cursor_pointer()
                        .text_xs()
                        .text_color(chip_fg)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(cur) = s.active_entry_mut() {
                                cur.selected_subject_index = Some(idx);
                            }
                            cx.notify();
                        }))
                        .child(format!("#{} {name}{manual_tag}", idx + 1)),
                );
            }
            content = content.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(muted)
                            .child(format!("主体 ({})", rec.subjects.len())),
                    )
                    .child(chips),
            );
        }

        // 2. 主体或顶层结果摘要
        let active_sub = entry.active_subject();
        let taxon = active_sub
            .and_then(|s| s.taxon.as_ref())
            .or(rec.taxon.as_ref());
        let confidence = active_sub.and_then(|s| s.confidence).or(rec.confidence);
        let candidates = active_sub
            .map(|s| s.candidates.as_slice())
            .unwrap_or(rec.candidates.as_slice());
        let gap = gap_to_runner_up(confidence, candidates);
        let failure = active_sub.map(|s| s.failure).unwrap_or(rec.failure_stage);

        let title = taxon
            .map(|t| t.display_name())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未能识别到明确物种".to_string());
        let latin = taxon
            .map(|t| t.latin_name.clone())
            .filter(|s| !s.is_empty());

        let metrics_text = match (confidence, gap) {
            (Some(c), Some(g)) => format!("相似度 {c:.1}%  间隔 {g:.1}"),
            (Some(c), None) => format!("相似度 {c:.1}%"),
            _ => String::new(),
        };

        let copy_single_text = taxon.map(format_species_copy_text).unwrap_or_default();
        let copy_all_text = if rec.subjects.len() > 1 {
            format_all_subjects_copy_text(&rec.subjects)
        } else {
            String::new()
        };

        let model_tag = classifier_mode_label(entry.classifier_mode_used);
        content = content.child(
            v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(radius)
                .bg(theme.background)
                .border(BORDER_WIDTH)
                .border_color(border)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(16.))
                                .font_semibold()
                                .text_color(fg)
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(theme.secondary)
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .text_xs()
                                .text_color(muted)
                                .child(model_tag),
                        ),
                )
                .when_some(latin, |el, lat| {
                    el.child(
                        div()
                            .text_xs()
                            .italic()
                            .text_color(muted)
                            .child(lat),
                    )
                })
                .when(!metrics_text.is_empty(), |el| {
                    el.child(
                        div()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(muted)
                            .child(metrics_text),
                    )
                })
                .when(failure != RecognitionFailureStage::None, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(sem.review)
                            .child(format!("阶段提示：{}（可尝试手动框选鸟体）", failure.user_message())),
                    )
                })
                .when(!copy_single_text.is_empty() || !copy_all_text.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_1p5()
                            .pt_1()
                            .when(!copy_single_text.is_empty(), |row| {
                                let text = copy_single_text.clone();
                                row.child(
                                    Button::new("quick-id-copy-species")
                                        .primary()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .label("复制物种名")
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            copy_text_with_feedback(s, text.clone(), "物种名");
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(!copy_all_text.is_empty(), |row| {
                                let text = copy_all_text.clone();
                                row.child(
                                    Button::new("quick-id-copy-all-species")
                                        .secondary()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .label("复制全部")
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            copy_text_with_feedback(s, text.clone(), "全部物种");
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                }),
        );

        // 3. 分类层级（目 / 科 / 属）
        if let Some(t) = taxon
            && !t.ranks.is_empty()
        {
            let rank_pairs: Vec<(&str, &str)> = [
                ("目", t.ranks.get(3).map(String::as_str).unwrap_or("")),
                ("科", t.ranks.get(4).map(String::as_str).unwrap_or("")),
                ("属", t.ranks.get(5).map(String::as_str).unwrap_or("")),
            ]
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .collect();
            if !rank_pairs.is_empty() {
                content = content.child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_1p5()
                        .children(rank_pairs.into_iter().map(|(k, v)| {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(radius)
                                .bg(theme.background)
                                .border(BORDER_WIDTH)
                                .border_color(border)
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{k} {v}"))
                        })),
                );
            }
        }

        // 4. Top-5 备选列表（点击即复制）
        if !candidates.is_empty() {
            let rows: Vec<AnyElement> = candidates
                .iter()
                .take(5)
                .enumerate()
                .map(|(ix, cand)| {
                    let display = cand
                        .taxon
                        .as_ref()
                        .map(|t| t.display_name())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("类别 #{}", cand.class_index));
                    let latin = cand
                        .taxon
                        .as_ref()
                        .map(|t| t.latin_name.clone())
                        .filter(|s| !s.is_empty());
                    let copy_val = cand
                        .taxon
                        .as_ref()
                        .map(format_species_copy_text)
                        .unwrap_or_else(|| display.clone());
                    let conf_str = format!("{:.1}%", cand.confidence);
                    let hover_bg = theme.accent;

                    h_flex()
                        .id(SharedString::from(format!("quick-id-cand-{ix}")))
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .rounded(radius)
                        .bg(theme.background)
                        .border(BORDER_WIDTH)
                        .border_color(border)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .tooltip(|w, cx| Tooltip::new("点击复制该候选物种名").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            copy_text_with_feedback(s, copy_val.clone(), "候选物种");
                            cx.notify();
                        }))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(fg)
                                        .child(format!("{}. {display}", ix + 2)),
                                )
                                .when_some(latin, |col, lat| {
                                    col.child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_xs()
                                            .italic()
                                            .text_color(muted)
                                            .child(lat),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(muted)
                                .child(conf_str),
                        )
                        .into_any_element()
                })
                .collect();

            content = content.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(muted)
                            .child("备选物种（点击复制）"),
                    )
                    .children(rows),
            );
        }

        content
    }

    fn render_history_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let radius = theme.radius;
        let n = self.entries.len();
        let content_width = (n as f32) * HISTORY_CARD_W
            + (n.saturating_sub(1) as f32) * HISTORY_CARD_GAP
            + HISTORY_PAD_X * 2.0;

        let cards = h_flex()
            .h_full()
            .items_center()
            .px(px(HISTORY_PAD_X))
            .gap(px(HISTORY_CARD_GAP))
            .children(self.entries.iter().map(|entry| {
                let id = entry.id;
                let selected = self.active_id == Some(id);
                let (tw, th) = fit_in_rect((44.0, 44.0), entry.orig_dims);
                let species_label = if entry.recognizing {
                    "识别中…".to_string()
                } else if entry.error.is_some() {
                    "识别失败".to_string()
                } else {
                    entry
                        .active_subject()
                        .and_then(|s| s.taxon.as_ref())
                        .or_else(|| entry.recognition.as_ref().and_then(|r| r.taxon.as_ref()))
                        .map(|t| t.display_name())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "未检出物种".to_string())
                };
                let hover_bg = theme.accent;

                h_flex()
                    .id(SharedString::from(format!("quick-id-hist-{id}")))
                    .w(px(HISTORY_CARD_W))
                    .h(px(56.))
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .px_1p5()
                    .rounded(radius)
                    .bg(if selected {
                        primary.opacity(0.14)
                    } else {
                        theme.background
                    })
                    .border(BORDER_WIDTH)
                    .border_color(if selected { primary } else { border })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.select_entry(id);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(44.))
                            .flex_shrink_0()
                            .rounded(radius)
                            .bg(theme.tab_bar)
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(
                                img(ImageSource::Render(entry.thumb_image.clone()))
                                    .w(px(tw))
                                    .h(px(th))
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(fg)
                                    .child(species_label),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!(
                                        "{} {}",
                                        entry.source.badge_label(),
                                        entry.captured_at
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("quick-id-hist-del-{id}")))
                            .flex_shrink_0()
                            .size(px(20.))
                            .rounded(radius)
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.remove_entry(id);
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::X).size(px(11.)).text_color(muted)),
                    )
            }));

        h_flex()
            .w_full()
            .h(px(78.))
            .flex_shrink_0()
            .items_center()
            .bg(theme.sidebar)
            .border_t(BORDER_WIDTH)
            .border_color(border)
            .child(
                v_flex()
                    .w(px(92.))
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .px_2()
                    .border_r(BORDER_WIDTH)
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(fg)
                            .child(format!("历史 ({n})")),
                    )
                    .child(
                        Button::new("quick-id-clear-history")
                            .ghost()
                            .xsmall()
                            .label("清空")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.clear_history();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                scroll_area_h(
                    "quick-identify-history-scroll",
                    &self.history_scroll,
                    content_width,
                    cards,
                )
                .flex_1()
                .min_w_0()
                .h_full(),
            )
            .into_any_element()
    }
}

fn render_stage_bbox(
    sub: &SubjectRecognition,
    selected: bool,
    img_w: f32,
    img_h: f32,
    sem: &crate::theme::SemanticColors,
    popover_bg: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
    primary_fg: gpui_kit::Hsla,
) -> AnyElement {
    let bx = sub.bbox.x1.clamp(0.0, 1.0) * img_w;
    let by = sub.bbox.y1.clamp(0.0, 1.0) * img_h;
    let bw = ((sub.bbox.x2 - sub.bbox.x1).clamp(0.0, 1.0) * img_w).max(6.0);
    let bh = ((sub.bbox.y2 - sub.bbox.y1).clamp(0.0, 1.0) * img_h).max(6.0);

    let color = if selected {
        sem.bbox_selected
    } else if sub.taxon.is_some() {
        sem.bbox_unselected
    } else {
        sem.bbox_review
    };
    let border_w = if selected { 2.0 } else { 1.5 };
    let label = sub
        .taxon
        .as_ref()
        .map(|t| t.display_name())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "未检出".to_string());
    let badge_text = if selected || bw >= 64.0 {
        format!("#{} {label}", sub.index + 1)
    } else {
        format!("#{}", sub.index + 1)
    };
    // 标签置于框外上方（贴顶时置于框外下方），避免小鸟被实心标签遮挡
    let place_below = by < 24.0;

    let badge = if selected {
        div()
            .absolute()
            .left(px(-1.))
            .top(if place_below { px(bh + 2.) } else { px(-22.) })
            .max_w(px(180.))
            .px_1p5()
            .py(px(1.))
            .rounded(px(2.))
            .bg(color)
            .text_xs()
            .font_semibold()
            .text_color(primary_fg)
            .whitespace_nowrap()
            .truncate()
            .child(badge_text)
    } else {
        div()
            .absolute()
            .left(px(-1.))
            .top(if place_below { px(bh + 2.) } else { px(-22.) })
            .max_w(px(150.))
            .px_1p5()
            .py(px(1.))
            .rounded(px(2.))
            .bg(popover_bg)
            .border(BORDER_WIDTH)
            .border_color(color)
            .text_xs()
            .font_semibold()
            .text_color(fg)
            .whitespace_nowrap()
            .truncate()
            .child(badge_text)
    };

    div()
        .absolute()
        .left(px(bx))
        .top(px(by))
        .w(px(bw))
        .h(px(bh))
        .border(px(border_w))
        .border_color(color)
        .bg(color.opacity(if selected { 0.08 } else { 0.03 }))
        .child(badge)
        .into_any_element()
}
