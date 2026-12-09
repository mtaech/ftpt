//! Lightroom 级无损裁切与拉直画布舞台视图。
//!
//! - Zone A 中性校准背景 + 完整原图（旋转时经 `RenderImage` 实时展示原图外半透明裁切遮罩）；
//! - 矢量叠加层：四侧暗角遮罩 + 12×12 旋转细网格 + 8 套构图参考线（含黄金螺旋）+ 8 手柄裁切框；
//! - 鼠标直操作：8 手柄射线缩放（`Alt` 中心对称、`Shift` 临时反锁比例、角拖过对角线自动翻横竖）、
//!   框内平移、框外旋转、拉直尺划线校正、`双击`确认、`右键`取消当前拖拽/拉直；
//! - 左上角实时像素/比例/角度胶囊 + 底部悬浮工具条（`<= 580px`，0.5px 边框，零中点）。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, BorderStyle, Bounds, Context, Corners, CursorStyle, Edges, Hsla, ImageSource,
    IntoElement, MouseButton, PathBuilder, Pixels, StyledImage as _, TestSupportExt as _, Window,
    canvas, div, fill, img, point, prelude::*, px, quad, rgba, size, transparent_black,
};
use photo_domain::CaptureMeta;
use photo_engine::crop::{
    CropHandle, angle_from_straighten_line, drag_crop_handle, move_crop_box,
    rotate_crop_preserving_frame,
};

use crate::actions::{
    CancelCrop, ConfirmCrop, CycleCropGuide, FlipCropOrientation, FlipHorizontal, FlipVertical,
    ResetCrop, Rotate90Ccw, Rotate90Cw, ToggleCropAspectLock, ToggleCropStraighten,
};
use crate::image::source_file_of;
use crate::model::crop::{
    CropCursor, CropDragState, CropOverlayVisibility, CropStageLayout, cursor_for_hit,
    fine_rotation_grid_segments, format_crop_hud_status, golden_spiral_polyline,
    guide_line_segments, hit_test_crop_overlay,
};
use crate::state::AppState;
use crate::state::engine_ops::load_preview_image;
use crate::theme::{
    BORDER_WIDTH, is_dark, lights_out_chrome, lights_out_floating, viewing_canvas_style,
};

/// 渲染裁切与拉直全舞台视图（替换常规预览主区域，保留底部胶片条）。
pub fn render_crop_stage(
    state: &mut AppState,
    meta: &CaptureMeta,
    container_w: f64,
    container_h: f64,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> AnyElement {
    let orig_w = meta.image_width.unwrap_or(4000).max(1);
    let orig_h = meta.image_height.unwrap_or(3000).max(1);
    let crop = state.crop_draft.sanitized();

    let source = source_file_of(meta);
    let crop_canvas_img = state
        .crop_canvas_image
        .as_ref()
        .filter(|(p, _)| p == &meta.primary_path)
        .map(|(_, img)| img.clone());
    let raw_base = state
        .preview_base_image
        .as_ref()
        .filter(|(p, _)| p == &meta.primary_path)
        .map(|(_, img)| img.clone());
    // 只有未经过裁切/调色烘焙的 preview_image 才可复用为未裁底座，避免闪出旧裁片
    let untoned_master = (!state.adjust_preview_toned)
        .then(|| {
            state
                .preview_image
                .as_ref()
                .filter(|(p, _)| p == &meta.primary_path)
                .map(|(_, img)| img.clone())
        })
        .flatten();

    if crop_canvas_img.is_none()
        && raw_base.is_none()
        && untoned_master.is_none()
        && state.preview_request.as_deref() != Some(meta.primary_path.as_str())
        && let Some(src) = source.clone()
    {
        state.preview_request = Some(meta.primary_path.clone());
        load_preview_image(
            cx.entity().clone(),
            state.image_manager.clone(),
            meta.primary_path.clone(),
            src,
            false,
            cx,
        );
    }

    let thumb_fallback = state.image_manager.ready_thumb_for_meta(meta);

    let img_source: Option<ImageSource> = if let Some(render_img) = crop_canvas_img {
        Some(ImageSource::Render(render_img))
    } else if let Some(base) = raw_base {
        Some(base.into())
    } else if let Some(master) = untoned_master {
        Some(master.into())
    } else {
        thumb_fallback.map(Into::into)
    };

    let layout = CropStageLayout::compute((container_w, container_h), (orig_w, orig_h), &crop);
    let (img_x, img_y, img_w, img_h) = layout.rotated_image_rect_px();
    let hud_readout = format_crop_hud_status(&crop, orig_w, orig_h);

    let lights_active = state.lights_out.is_active();
    let canvas_style = viewing_canvas_style(state.app_config.viewing_background, cx);
    let dark_theme = is_dark(cx);
    let stage_bg = if lights_active {
        crate::theme::hex_to_hsla(crate::theme::CANVAS_BLACKOUT_BG)
    } else {
        canvas_style.bg
    };

    let cursor_mode = cursor_for_hit(state.crop_hover, state.crop_straighten_tool);
    let cursor_style = match (&state.crop_drag, cursor_mode) {
        (CropDragState::StraightenLine { .. }, _) | (_, CropCursor::Crosshair) => {
            CursorStyle::Crosshair
        }
        (CropDragState::Move { .. }, _) | (CropDragState::Rotate { .. }, _) => {
            CursorStyle::ClosedHand
        }
        (_, CropCursor::Move) => CursorStyle::OpenHand,
        (_, CropCursor::Rotate) => CursorStyle::PointingHand,
        (_, CropCursor::NsResize) => CursorStyle::ResizeUpDown,
        (_, CropCursor::EwResize) => CursorStyle::ResizeLeftRight,
        (_, CropCursor::NwseResize) => CursorStyle::ResizeUpLeftDownRight,
        (_, CropCursor::NeswResize) => CursorStyle::ResizeUpRightDownLeft,
    };

    // 记录视口在窗口坐标系下的真实原点与宽高，确保鼠标热区与 canvas 矢量线像素级对齐
    let vp_bounds = Rc::new(Cell::new((0.0_f64, 0.0_f64, container_w, container_h)));
    let vp_prepaint = vp_bounds.clone();
    let vp_down = vp_bounds.clone();
    let vp_move = vp_bounds.clone();
    let prepaint_entity = cx.entity().clone();

    let drag_state = state.crop_drag;
    let hover_hit = state.crop_hover;
    let guide_mode = state.crop_guide;
    let guide_orient = state.crop_guide_orientation;
    let guide_vis = state.crop_guide_visibility;
    let straighten_drag = match drag_state {
        CropDragState::StraightenLine {
            start_pos,
            end_pos,
            start_crop,
        } => Some((start_pos, end_pos, start_crop.angle)),
        _ => None,
    };

    let theme = cx.theme();
    let primary = if lights_active && theme.primary.l < 0.45 {
        Hsla {
            l: 0.68,
            ..theme.primary
        }
    } else {
        theme.primary
    };
    let pill_bg = if lights_active {
        rgba(0x1416_15eb).into()
    } else {
        theme.popover.opacity(0.92)
    };
    let pill_border = if lights_active {
        rgba(0xffff_ff28).into()
    } else {
        theme.border
    };
    let pill_fg = if lights_active {
        rgba(0xeded_efff).into()
    } else {
        theme.foreground
    };
    let mono = theme.mono_font_family.clone();
    let radius = theme.radius;

    let overlay_canvas = canvas(
        |bounds, _window, _cx| bounds,
        move |bounds: Bounds<Pixels>, _prepaint, window, _cx| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let vw = f32::from(bounds.size.width) as f64;
            let vh = f32::from(bounds.size.height) as f64;
            let cur_layout = CropStageLayout::compute((vw, vh), (orig_w, orig_h), &crop);
            let (rx, ry, rw, rh) = cur_layout.crop_rect_px(&crop);
            let fx = ox + rx as f32;
            let fy = oy + ry as f32;
            let fw = rw as f32;
            let fh = rh as f32;
            let vx2 = ox + vw as f32;
            let vy2 = oy + vh as f32;

            // 1. 裁切框外四片暗角遮罩（交互旋转/拖拽时适度加深，突出取景范围）
            let scrim: Hsla = if drag_state.is_active() {
                rgba(0x0000_00c8).into()
            } else {
                rgba(0x0000_00a6).into()
            };
            let top_h = (fy - oy).max(0.0);
            if top_h > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(ox), px(oy)), size(px(vw as f32), px(top_h))),
                    scrim,
                ));
            }
            let bot_y = fy + fh;
            let bot_h = (vy2 - bot_y).max(0.0);
            if bot_h > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(ox), px(bot_y)), size(px(vw as f32), px(bot_h))),
                    scrim,
                ));
            }
            let mid_h = fh.max(0.0);
            let left_w = (fx - ox).max(0.0);
            if left_w > 0.0 && mid_h > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(ox), px(fy)), size(px(left_w), px(mid_h))),
                    scrim,
                ));
            }
            let right_x = fx + fw;
            let right_w = (vx2 - right_x).max(0.0);
            if right_w > 0.0 && mid_h > 0.0 {
                window.paint_quad(fill(
                    Bounds::new(point(px(right_x), px(fy)), size(px(right_w), px(mid_h))),
                    scrim,
                ));
            }

            // 2. 构图参考线 / 旋转 12×12 细对齐网格
            let guide_color: Hsla = rgba(0xffff_ff78).into();
            let fine_color: Hsla = rgba(0xffff_ff60).into();
            if drag_state.is_rotating() {
                for (p1, p2) in fine_rotation_grid_segments((fx, fy, fw, fh)) {
                    let mut pb = PathBuilder::stroke(px(1.0));
                    pb.move_to(point(px(p1.0), px(p1.1)));
                    pb.line_to(point(px(p2.0), px(p2.1)));
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, fine_color);
                    }
                }
            } else {
                let show_guides = match guide_vis {
                    CropOverlayVisibility::Always => true,
                    CropOverlayVisibility::Auto => drag_state.is_active() || hover_hit.is_some(),
                    CropOverlayVisibility::Never => false,
                };
                if show_guides {
                    for (p1, p2) in guide_line_segments((fx, fy, fw, fh), guide_mode, guide_orient)
                    {
                        let mut pb = PathBuilder::stroke(px(1.0));
                        pb.move_to(point(px(p1.0), px(p1.1)));
                        pb.line_to(point(px(p2.0), px(p2.1)));
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, guide_color);
                        }
                    }
                    if guide_mode == crate::model::crop::CropGuideMode::GoldenSpiral {
                        let pts = golden_spiral_polyline((fx, fy, fw, fh), guide_orient);
                        if pts.len() >= 2 {
                            let mut pb = PathBuilder::stroke(px(1.25));
                            pb.move_to(point(px(pts[0].0), px(pts[0].1)));
                            for pt in &pts[1..] {
                                pb.line_to(point(px(pt.0), px(pt.1)));
                            }
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, rgba(0xffff_ffb0));
                            }
                        }
                    }
                }
            }

            // 3. 1px 纯白外框 + 8 手柄（4 L 形角标 + 4 边中点条）
            let frame_bounds = Bounds::new(point(px(fx), px(fy)), size(px(fw), px(fh)));
            window.paint_quad(quad(
                frame_bounds,
                Corners::default(),
                transparent_black(),
                Edges::all(px(1.0)),
                rgba(0xffff_ffe6),
                BorderStyle::Solid,
            ));

            let active_handle = match drag_state {
                CropDragState::Handle { handle, .. } => Some(handle),
                _ => match hover_hit {
                    Some(crate::model::crop::CropHit::Handle(h)) => Some(h),
                    _ => None,
                },
            };
            let handle_color = |h: CropHandle| -> Hsla {
                if active_handle == Some(h) {
                    primary
                } else {
                    rgba(0xffff_ffff).into()
                }
            };

            let arm = (fw.min(fh) * 0.25).clamp(8.0, 16.0);
            let thick = 3.0_f32;
            let bar_len_h = (fw * 0.22).clamp(12.0, 22.0);
            let bar_len_v = (fh * 0.22).clamp(12.0, 22.0);

            // 四角 L 形手柄
            let c_tl = handle_color(CropHandle::TopLeft);
            window.paint_quad(fill(
                Bounds::new(point(px(fx - 1.0), px(fy - 1.0)), size(px(arm), px(thick))),
                c_tl,
            ));
            window.paint_quad(fill(
                Bounds::new(point(px(fx - 1.0), px(fy - 1.0)), size(px(thick), px(arm))),
                c_tl,
            ));

            let c_tr = handle_color(CropHandle::TopRight);
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx + fw + 1.0 - arm), px(fy - 1.0)),
                    size(px(arm), px(thick)),
                ),
                c_tr,
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx + fw + 1.0 - thick), px(fy - 1.0)),
                    size(px(thick), px(arm)),
                ),
                c_tr,
            ));

            let c_bl = handle_color(CropHandle::BottomLeft);
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx - 1.0), px(fy + fh + 1.0 - thick)),
                    size(px(arm), px(thick)),
                ),
                c_bl,
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx - 1.0), px(fy + fh + 1.0 - arm)),
                    size(px(thick), px(arm)),
                ),
                c_bl,
            ));

            let c_br = handle_color(CropHandle::BottomRight);
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx + fw + 1.0 - arm), px(fy + fh + 1.0 - thick)),
                    size(px(arm), px(thick)),
                ),
                c_br,
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx + fw + 1.0 - thick), px(fy + fh + 1.0 - arm)),
                    size(px(thick), px(arm)),
                ),
                c_br,
            ));

            // 四边中点条手柄
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx + (fw - bar_len_h) * 0.5), px(fy - 1.0)),
                    size(px(bar_len_h), px(thick)),
                ),
                handle_color(CropHandle::Top),
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(
                        px(fx + (fw - bar_len_h) * 0.5),
                        px(fy + fh + 1.0 - thick),
                    ),
                    size(px(bar_len_h), px(thick)),
                ),
                handle_color(CropHandle::Bottom),
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(px(fx - 1.0), px(fy + (fh - bar_len_v) * 0.5)),
                    size(px(thick), px(bar_len_v)),
                ),
                handle_color(CropHandle::Left),
            ));
            window.paint_quad(fill(
                Bounds::new(
                    point(
                        px(fx + fw + 1.0 - thick),
                        px(fy + (fh - bar_len_v) * 0.5),
                    ),
                    size(px(thick), px(bar_len_v)),
                ),
                handle_color(CropHandle::Right),
            ));

            // 4. 拉直尺参考线
            if let Some((sp, ep, _)) = straighten_drag {
                let mut pb = PathBuilder::stroke(px(2.0));
                pb.move_to(point(px(ox + sp.0 as f32), px(oy + sp.1 as f32)));
                pb.line_to(point(px(ox + ep.0 as f32), px(oy + ep.1 as f32)));
                if let Ok(path) = pb.build() {
                    window.paint_path(path, primary);
                }
                for (px_x, px_y) in [(sp.0, sp.1), (ep.0, ep.1)] {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px(ox + px_x as f32 - 3.5), px(oy + px_y as f32 - 3.5)),
                            size(px(7.0), px(7.0)),
                        ),
                        rgba(0xffff_ffff),
                    ));
                }
            }
        },
    )
    .size_full();

    let straighten_pill = straighten_drag.and_then(|(sp, ep, base_ang)| {
        let next_ang = angle_from_straighten_line(sp, ep, base_ang)?;
        let delta = next_ang - base_ang;
        let label = format!("拉直 {next_ang:+.1}°（偏差 {delta:+.1}°）");
        Some(
            div()
                .absolute()
                .left(px((ep.0 as f32 + 14.0).clamp(12.0, (container_w as f32 - 190.0).max(12.0))))
                .top(px((ep.1 as f32 - 16.0).clamp(12.0, (container_h as f32 - 42.0).max(12.0))))
                .px_2()
                .py(px(3.))
                .rounded(radius)
                .bg(pill_bg)
                .border(BORDER_WIDTH)
                .border_color(pill_border)
                .font_family(mono.clone())
                .text_xs()
                .text_color(pill_fg)
                .child(label),
        )
    });

    let bottom_hud = render_crop_bottom_hud(state, cx);

    v_flex()
        .w_full()
        .h_full()
        .bg(stage_bg)
        .relative()
        .overflow_hidden()
        .child(
            div()
                .id("crop-stage-viewport")
                .test_support()
                .w_full()
                .flex_1()
                .relative()
                .overflow_hidden()
                .bg(stage_bg)
                .cursor(cursor_style)
                .on_prepaint(move |bounds, _window, cx| {
                    let ox = f32::from(bounds.origin.x) as f64;
                    let oy = f32::from(bounds.origin.y) as f64;
                    let w = f32::from(bounds.size.width) as f64;
                    let h = f32::from(bounds.size.height) as f64;
                    vp_prepaint.set((ox, oy, w, h));
                    if w > 10.0 && h > 10.0 {
                        prepaint_entity.update(cx, |state, cx| {
                            let changed = match state.preview_viewport_size {
                                Some((cw, ch)) => (cw - w).abs() >= 1.0 || (ch - h).abs() >= 1.0,
                                None => true,
                            };
                            if changed {
                                state.preview_viewport_size = Some((w, h));
                                cx.notify();
                            }
                        });
                    }
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |state, event: &gpui_kit::MouseDownEvent, window, cx| {
                        if let Some(focus) = state.focus_handle.clone() {
                            focus.focus(window, cx);
                        }
                        if event.click_count >= 2 {
                            state.confirm_crop(Some(window), cx);
                            return;
                        }
                        let (ox, oy, vw, vh) = vp_down.get();
                        let local = (
                            f32::from(event.position.x) as f64 - ox,
                            f32::from(event.position.y) as f64 - oy,
                        );
                        let (ow, oh) = state.primary_original_dims();
                        let cur = state.crop_draft.sanitized();
                        let st_layout = CropStageLayout::compute((vw, vh), (ow, oh), &cur);

                        if state.crop_straighten_tool || event.modifiers.control {
                            state.crop_drag = CropDragState::StraightenLine {
                                start_pos: local,
                                end_pos: local,
                                start_crop: cur,
                            };
                            cx.notify();
                            return;
                        }

                        let hit = hit_test_crop_overlay(local, st_layout.crop_rect_px(&cur));
                        match hit {
                            crate::model::crop::CropHit::Handle(handle) => {
                                state.crop_rotate_base = None;
                                state.crop_drag = CropDragState::Handle {
                                    handle,
                                    start_pos: local,
                                    start_crop: cur,
                                };
                            }
                            crate::model::crop::CropHit::Inside => {
                                state.crop_rotate_base = None;
                                state.crop_drag = CropDragState::Move {
                                    start_pos: local,
                                    start_crop: cur,
                                };
                            }
                            crate::model::crop::CropHit::OutsideRotate => {
                                state.crop_rotate_base.get_or_insert(cur);
                                let start_pointer_angle = (local.1 - st_layout.center_y)
                                    .atan2(local.0 - st_layout.center_x);
                                state.crop_drag = CropDragState::Rotate {
                                    center_pos: (st_layout.center_x, st_layout.center_y),
                                    start_pointer_angle,
                                    start_crop: cur,
                                };
                            }
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(
                    move |state, event: &gpui_kit::MouseMoveEvent, window, cx| {
                        let (ox, oy, vw, vh) = vp_move.get();
                        let local = (
                            f32::from(event.position.x) as f64 - ox,
                            f32::from(event.position.y) as f64 - oy,
                        );
                        let (ow, oh) = state.primary_original_dims();
                        let cur = state.crop_draft.sanitized();
                        let st_layout = CropStageLayout::compute((vw, vh), (ow, oh), &cur);

                        match state.crop_drag {
                            CropDragState::Handle {
                                handle,
                                start_pos,
                                start_crop,
                            } => {
                                let start_layout = CropStageLayout::compute(
                                    (vw, vh),
                                    (ow, oh),
                                    &start_crop,
                                );
                                let (dx_img, dy_img) = start_layout.screen_delta_to_image_px(
                                    local.0 - start_pos.0,
                                    local.1 - start_pos.1,
                                );
                                let lock = start_crop.aspect_locked ^ event.modifiers.shift;
                                let alt = event.modifiers.alt;
                                let next = drag_crop_handle(
                                    &start_crop,
                                    handle,
                                    dx_img,
                                    dy_img,
                                    ow,
                                    oh,
                                    lock,
                                    alt,
                                );
                                state.apply_crop_edit(next, true, false, Some(window), cx);
                            }
                            CropDragState::Move {
                                start_pos,
                                start_crop,
                            } => {
                                let start_layout = CropStageLayout::compute(
                                    (vw, vh),
                                    (ow, oh),
                                    &start_crop,
                                );
                                let (dx_img, dy_img) = start_layout.screen_delta_to_image_px(
                                    local.0 - start_pos.0,
                                    local.1 - start_pos.1,
                                );
                                let next = move_crop_box(&start_crop, dx_img, dy_img, ow, oh);
                                state.apply_crop_edit(next, true, false, Some(window), cx);
                            }
                            CropDragState::Rotate {
                                center_pos,
                                start_pointer_angle,
                                start_crop,
                            } => {
                                let cur_ang =
                                    (local.1 - center_pos.1).atan2(local.0 - center_pos.0);
                                let mut delta_rad = cur_ang - start_pointer_angle;
                                if delta_rad > std::f64::consts::PI {
                                    delta_rad -= std::f64::consts::TAU;
                                } else if delta_rad < -std::f64::consts::PI {
                                    delta_rad += std::f64::consts::TAU;
                                }
                                let base = state.crop_rotate_base.unwrap_or(start_crop);
                                let target_deg = start_crop.angle + delta_rad.to_degrees() as f32;
                                let next = rotate_crop_preserving_frame(&base, target_deg, ow, oh);
                                state.apply_crop_edit(next, true, true, Some(window), cx);
                            }
                            CropDragState::StraightenLine {
                                start_pos,
                                start_crop,
                                ..
                            } => {
                                state.crop_drag = CropDragState::StraightenLine {
                                    start_pos,
                                    end_pos: local,
                                    start_crop,
                                };
                                cx.notify();
                            }
                            CropDragState::None => {
                                let hit = hit_test_crop_overlay(local, st_layout.crop_rect_px(&cur));
                                if state.crop_hover != Some(hit) {
                                    state.crop_hover = Some(hit);
                                    cx.notify();
                                }
                            }
                        }
                    },
                ))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|state, _event: &gpui_kit::MouseUpEvent, window, cx| {
                        match state.crop_drag {
                            CropDragState::StraightenLine {
                                start_pos,
                                end_pos,
                                start_crop,
                            } => {
                                state.crop_drag = CropDragState::None;
                                state.crop_straighten_tool = false;
                                if let Some(new_angle) =
                                    angle_from_straighten_line(start_pos, end_pos, start_crop.angle)
                                {
                                    let base = *state.crop_rotate_base.get_or_insert(start_crop);
                                    let (ow, oh) = state.primary_original_dims();
                                    let next =
                                        rotate_crop_preserving_frame(&base, new_angle, ow, oh);
                                    state.apply_crop_edit(next, false, true, Some(window), cx);
                                } else {
                                    cx.notify();
                                }
                            }
                            CropDragState::Handle { .. }
                            | CropDragState::Move { .. }
                            | CropDragState::Rotate { .. } => {
                                state.crop_drag = CropDragState::None;
                                state.request_crop_canvas_render(false, cx);
                                cx.notify();
                            }
                            CropDragState::None => {}
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|state, _event: &gpui_kit::MouseDownEvent, window, cx| {
                        match state.crop_drag {
                            CropDragState::Handle { start_crop, .. }
                            | CropDragState::Move { start_crop, .. }
                            | CropDragState::Rotate { start_crop, .. }
                            | CropDragState::StraightenLine { start_crop, .. } => {
                                state.crop_drag = CropDragState::None;
                                state.crop_rotate_base = None;
                                state.crop_draft = start_crop;
                                state.sync_crop_angle_slider(Some(window), cx);
                                state.request_crop_canvas_render(false, cx);
                                state.set_status_message("已取消当前裁切操作");
                                cx.notify();
                            }
                            CropDragState::None => {
                                if state.crop_straighten_tool {
                                    state.crop_straighten_tool = false;
                                    state.set_status_message("已关闭拉直尺");
                                    cx.notify();
                                }
                            }
                        }
                    }),
                )
                // 原图（或实时旋转 BGRA 画布）图层
                .when_some(img_source, |vp, src| {
                    vp.child(
                        div()
                            .id("crop-stage-image-layer")
                            .test_support()
                            .absolute()
                            .left(px(img_x as f32))
                            .top(px(img_y as f32))
                            .w(px(img_w as f32))
                            .h(px(img_h as f32))
                            .child(
                                img(src)
                                    .w_full()
                                    .h_full()
                                    .object_fit(gpui_kit::ObjectFit::Contain),
                            ),
                    )
                })
                // 矢量裁切叠加层
                .child(div().absolute().inset_0().child(overlay_canvas))
                // 左上角像素/比例/角度实时胶囊
                .child(
                    div()
                        .id("crop-hud-readout")
                        .test_support()
                        .absolute()
                        .top(px(12.))
                        .left(px(14.))
                        .px_2p5()
                        .py_1()
                        .rounded(radius)
                        .bg(pill_bg)
                        .border(BORDER_WIDTH)
                        .border_color(pill_border)
                        .font_family(mono)
                        .text_xs()
                        .text_color(pill_fg)
                        .child(hud_readout),
                )
                .when_some(straighten_pill, |vp, pill| vp.child(pill))
                .child(bottom_hud),
        )
        // 底部缩略图胶片条（关灯模式平滑隐藏，与常规预览一致）
        .child(lights_out_chrome(
            "lights-out-crop-filmstrip",
            super::filmstrip::render_filmstrip(state, window, cx),
            state.lights_out,
            false,
            dark_theme,
        ))
        .into_any_element()
}

/// 裁切编辑态底部精简悬浮 HUD（`<= 580px`，0.5px 发丝边框、零模糊、零中点）。
fn render_crop_bottom_hud(state: &AppState, cx: &mut Context<AppState>) -> AnyElement {
    let lights_active = state.lights_out.is_active();
    let dark = is_dark(cx) || lights_active;
    let theme = cx.theme();
    let (border, popover, fg, muted, hover_bg): (Hsla, Hsla, Hsla, Hsla, Hsla) = if lights_active {
        (
            rgba(0xffff_ff28).into(),
            rgba(0x1416_15eb).into(),
            rgba(0xeded_efff).into(),
            rgba(0xa0a2_a8ff).into(),
            rgba(0xffff_ff1a).into(),
        )
    } else {
        (
            theme.border,
            theme.popover.opacity(0.94),
            theme.foreground,
            theme.muted_foreground,
            theme.secondary_hover,
        )
    };
    let primary = if lights_active && theme.primary.l < 0.45 {
        Hsla {
            l: 0.68,
            ..theme.primary
        }
    } else {
        theme.primary
    };
    let radius = theme.radius;
    let radius_lg = theme.radius_lg;
    let sep = || div().flex_shrink_0().w(BORDER_WIDTH).h(px(14.)).mx(px(2.)).bg(border);

    let locked = state.crop_draft.aspect_locked;
    let lock_icon = if locked {
        IconName::Lock
    } else {
        IconName::LockOpen
    };
    let guide_label = state.crop_guide.label();

    div()
        .absolute()
        .bottom(px(14.))
        .w_full()
        .flex()
        .justify_center()
        .child(lights_out_floating(
            "lights-out-hud-crop",
            h_flex()
                .id("crop-bottom-hud")
                .test_support()
                .max_w(px(580.))
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(radius_lg)
                .bg(popover)
                .border(BORDER_WIDTH)
                .border_color(border)
                .shadow(crate::theme::floating_toolbar_shadow(cx))
                .text_xs()
                .child(hud_icon_btn(
                    "crop-hud-lock",
                    lock_icon,
                    "锁定/解锁宽高比 (A)",
                    locked,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(ToggleCropAspectLock), cx),
                ))
                .child(hud_icon_btn(
                    "crop-hud-flip-orient",
                    IconName::ArrowLeftRight,
                    "互换裁切框横竖方向 (X)",
                    false,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(FlipCropOrientation), cx),
                ))
                .child(hud_icon_btn(
                    "crop-hud-straighten",
                    IconName::Ruler,
                    "拉直尺（拖拽地平线或垂直线，也可按住 Ctrl 拖拽）",
                    state.crop_straighten_tool,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(ToggleCropStraighten), cx),
                ))
                .child(sep())
                .child(hud_icon_btn(
                    "crop-hud-ccw",
                    IconName::RotateCcw,
                    "逆时针旋转 90°",
                    false,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(Rotate90Ccw), cx),
                ))
                .child(hud_icon_btn(
                    "crop-hud-cw",
                    IconName::RotateCw,
                    "顺时针旋转 90°",
                    false,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(Rotate90Cw), cx),
                ))
                .child(hud_icon_btn(
                    "crop-hud-flip-h",
                    IconName::FlipHorizontal2,
                    "水平翻转",
                    state.crop_draft.flip_h,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(FlipHorizontal), cx),
                ))
                .child(hud_icon_btn(
                    "crop-hud-flip-v",
                    IconName::FlipVertical2,
                    "垂直翻转",
                    state.crop_draft.flip_v,
                    dark,
                    primary,
                    muted,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(FlipVertical), cx),
                ))
                .child(sep())
                .child(
                    div()
                        .id("crop-hud-guide")
                        .test_support()
                        .h(px(24.))
                        .px_2()
                        .rounded(radius)
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(fg)
                        .hover(move |s| s.bg(hover_bg))
                        .tooltip(|window, cx| {
                            Tooltip::new("循环切换构图参考线 (O) / Shift+O 切换方向")
                                .build(window, cx)
                        })
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(CycleCropGuide), cx);
                        })
                        .child(Icon::new(IconName::Grid3x3).size(px(13.)).text_color(muted))
                        .child(guide_label),
                )
                .child(sep())
                .child(hud_text_btn(
                    "crop-hud-reset",
                    "重置",
                    "重置裁切框 (Ctrl+Alt+R)",
                    fg,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(ResetCrop), cx),
                ))
                .child(hud_text_btn(
                    "crop-hud-cancel",
                    "取消",
                    "放弃本次裁切 (Esc)",
                    fg,
                    hover_bg,
                    radius,
                    |_, window, cx| window.dispatch_action(Box::new(CancelCrop), cx),
                ))
                .child(
                    div()
                        .id("crop-hud-confirm")
                        .test_support()
                        .h(px(24.))
                        .px_2p5()
                        .rounded(radius)
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .bg(primary)
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.primary_foreground)
                        .tooltip(|window, cx| {
                            Tooltip::new("应用裁切并退出 (Enter / R)").build(window, cx)
                        })
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ConfirmCrop), cx);
                        })
                        .child(Icon::new(IconName::Check).size(px(13.)).text_color(theme.primary_foreground))
                        .child("完成"),
                ),
            state.lights_out,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn hud_icon_btn(
    id: &'static str,
    icon: IconName,
    tip: &'static str,
    active: bool,
    dark: bool,
    primary: Hsla,
    muted: Hsla,
    hover_bg: Hsla,
    radius: Pixels,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let active_bg = primary.opacity(if dark { 0.22 } else { 0.14 });
    let active_border = primary.opacity(if dark { 0.65 } else { 0.55 });
    div()
        .id(id)
        .test_support()
        .w(px(24.))
        .h(px(24.))
        .rounded(radius)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .border(BORDER_WIDTH)
        .border_color(if active {
            active_border
        } else {
            rgba(0x0000_0000).into()
        })
        .bg(if active {
            active_bg
        } else {
            rgba(0x0000_0000).into()
        })
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .child(
            Icon::new(icon)
                .size(px(14.))
                .text_color(if active { primary } else { muted }),
        )
        .on_click(on_click)
}

fn hud_text_btn(
    id: &'static str,
    label: &'static str,
    tip: &'static str,
    fg: Hsla,
    hover_bg: Hsla,
    radius: Pixels,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .h(px(24.))
        .px_2()
        .rounded(radius)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_xs()
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_click(on_click)
        .child(label)
}
