//! 快速识图独立模态会话状态（纯内存临时识图，不写入 `.pt/` 或个人名录）。

use std::sync::Arc;

use gpui_kit::component::searchable_list::SearchableListDelegate as _;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::{
    App, Context, Entity, FocusHandle, RenderImage, ScrollHandle, SharedString, Subscription,
    WeakEntity, Window, prelude::*,
};
use photo_domain::{BBox, Recognition};
use photo_recognize::ClassifierMode;

use crate::model::preview_math::{
    clamp_pan_axis, cursor_zoom, effective_zoom, preview_center_offset, preview_fit,
    subject_center_transform, wheel_zoom_factor, zoom_step,
};
use crate::model::quick_identify::{
    MAX_QUICK_IDENTIFY_HISTORY, QuickIdentifySource, push_capped_front,
};
use crate::state::app_state::{AppState, ChoiceOption, ChoiceSelectState, choice_options};

/// 分类器模式的短显示标签。
pub fn classifier_mode_label(mode: ClassifierMode) -> &'static str {
    match mode {
        ClassifierMode::Auto => "自动",
        ClassifierMode::BirdTraceOnly => "BirdTrace",
        ClassifierMode::BioClipOnly => "BioCLIP 2",
    }
}

/// 快速识图预览渲染图长边上限（px）。
pub const QUICK_PREVIEW_MAX_EDGE: u32 = 1600;
/// 快速识图历史缩略图长边上限（px）。
pub const QUICK_THUMB_MAX_EDGE: u32 = 160;

/// 将内存 `DynamicImage` 转为 GPUI 原生 **BGRA** 通道序 `RenderImage`（按长边上限等比缩放）。
///
/// GPUI 的 `RenderImage` 内部固定期望 BGRA8 像素序；直接传 RGBA8 会出现蓝红反色。
pub fn dynamic_image_to_render_image(
    img: &image::DynamicImage,
    max_edge: u32,
) -> Arc<RenderImage> {
    let long = img.width().max(img.height());
    let resized = if max_edge > 0 && long > max_edge {
        std::borrow::Cow::Owned(img.resize(
            max_edge,
            max_edge,
            image::imageops::FilterType::Triangle,
        ))
    } else {
        std::borrow::Cow::Borrowed(img)
    };
    let mut bgra = resized.to_rgba8();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let frame = image::Frame::new(bgra);
    Arc::new(RenderImage::new([frame]))
}

/// 快速识图单条会话历史记录（纯内存，应用退出即销毁）。
#[derive(Clone)]
pub struct QuickIdentifyEntry {
    pub id: u64,
    pub source: QuickIdentifySource,
    pub display_name: String,
    pub captured_at: String,
    pub orig_dims: (u32, u32),
    /// 已 EXIF 旋正且长边 ≤ 2048px 的内存图像，供临时切换地区与手动拉框零重解秒认
    pub decoded: Arc<image::DynamicImage>,
    pub preview_image: Arc<RenderImage>,
    pub thumb_image: Arc<RenderImage>,
    pub recognition: Option<Recognition>,
    pub region_used: String,
    pub classifier_mode_used: ClassifierMode,
    pub selected_subject_index: Option<u32>,
    pub error: Option<String>,
    pub recognizing: bool,
}

impl QuickIdentifyEntry {
    /// 选中主体（优先 `selected_subject_index`，否则取 `subjects[0]`）。
    pub fn active_subject(&self) -> Option<&photo_domain::SubjectRecognition> {
        let rec = self.recognition.as_ref()?;
        self.selected_subject_index
            .and_then(|idx| rec.subjects.iter().find(|s| s.index == idx))
            .or_else(|| rec.subjects.first())
    }
}

/// 快速识图模态窗口的实体状态（与主图库完全隔离）。
pub struct QuickIdentifySession {
    pub parent: WeakEntity<AppState>,
    pub dialog_focus: FocusHandle,
    /// 临时识别地区（初始继承全局设置，仅作用于本弹窗，绝不改写 `AppConfig`）
    pub region: String,
    pub region_select: Entity<ChoiceSelectState>,
    pub _region_select_sub: Subscription,
    /// 当前选择的分类模型模式（默认 `Auto`；支持强制 `BirdTraceOnly` / `BioClipOnly`）
    pub classifier_mode: ClassifierMode,
    /// 本地模型目录是否同时包含 `models/birdtrace.onnx` 与 `data/taxon/birdtrace_map.json`
    pub birdtrace_available: bool,
    pub entries: Vec<QuickIdentifyEntry>,
    pub active_id: Option<u64>,
    next_entry_id: u64,
    pub job_gen: u64,
    pub show_bbox: bool,
    /// 舞台缩放口径（与 `preview_math` 一致：`1.0` = 适应窗口，`0.0` = 1:1 哨兵）
    pub zoom: f64,
    /// 舞台相对居中的平移偏移（px）
    pub pan: (f64, f64),
    /// 拖拽平移起始点（窗口坐标）
    pub pan_drag_start: Option<(f64, f64)>,
    /// 区分短按点选主体框与拖拽平移的鼠标按下坐标（阈值 5px）
    pub click_down_pos: Option<(f64, f64)>,
    pub region_select_mode: bool,
    pub region_shift_held: bool,
    pub region_drag_start: Option<(f64, f64)>,
    pub region_drag_current: Option<(f64, f64)>,
    pub region_bbox_pending: Option<BBox>,
    pub stage_viewport_size: Option<(f64, f64)>,
    pub image_screen_rect: Option<(f64, f64, f64, f64)>,
    /// 内联提示（文案，是否错误）
    pub notice: Option<(String, bool)>,
    /// 淘汰/清空后待在 `render` 中通过 `cx.drop_image` 释放的 GPU 纹理
    pub pending_drop_images: Vec<Arc<RenderImage>>,
    pub result_scroll: ScrollHandle,
    pub history_scroll: ScrollHandle,
}

impl QuickIdentifySession {
    pub fn new(
        parent: WeakEntity<AppState>,
        initial_region: String,
        birdtrace_available: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut region_items: Vec<(&str, &str)> = vec![("", "全国")];
        region_items.extend(photo_recognize::CHINA_PROVINCES.iter().map(|p| (*p, *p)));
        let region_options = choice_options(&region_items);
        let region_value: SharedString = initial_region.clone().into();
        let region_ix = region_options.position(&region_value);
        let region_select = cx.new(|cx| {
            SelectState::new(region_options, region_ix, window, cx).searchable(true)
        });
        let region_select_sub = cx.subscribe(
            &region_select,
            |this,
             _entity,
             event: &SelectEvent<gpui_kit::component::searchable_list::SearchableVec<ChoiceOption>>,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let next_region = value.as_ref().to_string();
                    if this.region != next_region {
                        this.region = next_region.clone();
                        let label = if next_region.is_empty() {
                            "全国".to_string()
                        } else {
                            next_region
                        };
                        this.notice = Some((
                            format!("临时识别地区已切为 {label}（不改全局设置）"),
                            false,
                        ));
                        cx.notify();
                        if this.active_id.is_some() {
                            cx.spawn(async move |weak, async_cx| {
                                let _ = async_cx.update(|cx| {
                                    if let Some(session) = weak.upgrade() {
                                        crate::state::engine_ops::re_recognize_active(session, cx);
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
            },
        );

        Self {
            parent,
            dialog_focus: cx.focus_handle(),
            region: initial_region,
            region_select,
            _region_select_sub: region_select_sub,
            classifier_mode: ClassifierMode::Auto,
            birdtrace_available,
            entries: Vec::new(),
            active_id: None,
            next_entry_id: 1,
            job_gen: 0,
            show_bbox: true,
            zoom: 1.0,
            pan: (0.0, 0.0),
            pan_drag_start: None,
            click_down_pos: None,
            region_select_mode: false,
            region_shift_held: false,
            region_drag_start: None,
            region_drag_current: None,
            region_bbox_pending: None,
            stage_viewport_size: None,
            image_screen_rect: None,
            notice: None,
            pending_drop_images: Vec::new(),
            result_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
        }
    }

    /// 分配下一条临时记录 ID。
    pub fn allocate_entry_id(&mut self) -> u64 {
        let id = self.next_entry_id;
        self.next_entry_id += 1;
        id
    }

    /// 是否有任何条目正在识别中（供空闲卸载保护判断）。
    pub fn is_recognizing(&self) -> bool {
        self.entries.iter().any(|e| e.recognizing)
    }

    /// 当前激活的历史条目。
    pub fn active_entry(&self) -> Option<&QuickIdentifyEntry> {
        let id = self.active_id?;
        self.entries.iter().find(|e| e.id == id)
    }

    /// 当前激活条目的可变引用。
    pub fn active_entry_mut(&mut self) -> Option<&mut QuickIdentifyEntry> {
        let id = self.active_id?;
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// 复位舞台缩放与平移至适应窗口。
    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.pan_drag_start = None;
        self.click_down_pos = None;
    }

    /// 计算当前舞台下「适应窗口」的基础缩放系数。
    pub fn stage_fit_scale(&self) -> Option<f64> {
        let vp = self.stage_viewport_size?;
        let dims = self.active_entry()?.orig_dims;
        Some(preview_fit(vp, (f64::from(dims.0), f64::from(dims.1))))
    }

    /// 按固定倍率缩放（工具栏 `+`/`-` 与 `=`/`-` 快捷键共用）。
    pub fn zoom_by_factor(&mut self, factor: f64) -> bool {
        let Some(vp) = self.stage_viewport_size else {
            return false;
        };
        let Some(dims) = self.active_entry().map(|e| e.orig_dims) else {
            return false;
        };
        let natural = (f64::from(dims.0), f64::from(dims.1));
        let fit = preview_fit(vp, natural);
        let next_zoom = zoom_step(self.zoom, fit, factor);
        let scale = fit * effective_zoom(next_zoom, fit);
        let disp = (natural.0 * scale, natural.1 * scale);
        self.zoom = next_zoom;
        self.pan = (
            clamp_pan_axis(disp.0, vp.0, self.pan.0),
            clamp_pan_axis(disp.1, vp.1, self.pan.1),
        );
        true
    }

    /// 围绕鼠标指针坐标缩放（保持指针下的图像点不漂移）。
    pub fn zoom_at_cursor(&mut self, wheel_px: f64, cursor_window: (f64, f64)) -> bool {
        let (Some(rect), Some(container)) = (self.image_screen_rect, self.stage_viewport_size)
        else {
            return false;
        };
        let disp = (rect.2, rect.3);
        if disp.0 <= 0.0 || disp.1 <= 0.0 || container.0 <= 0.0 || container.1 <= 0.0 {
            return false;
        }
        self.pan = (
            clamp_pan_axis(disp.0, container.0, self.pan.0),
            clamp_pan_axis(disp.1, container.1, self.pan.1),
        );
        let origin = (
            preview_center_offset(disp.0, container.0) + self.pan.0,
            preview_center_offset(disp.1, container.1) + self.pan.1,
        );
        let cursor = (
            cursor_window.0 - (rect.0 - origin.0),
            cursor_window.1 - (rect.1 - origin.1),
        );
        let fit = self.stage_fit_scale().unwrap_or(1.0);
        let Some((next_zoom, next_pan)) = cursor_zoom(
            self.zoom,
            fit,
            disp,
            container,
            self.pan,
            cursor,
            wheel_zoom_factor(wheel_px),
        ) else {
            return false;
        };
        self.zoom = next_zoom;
        self.pan = next_pan;
        true
    }

    /// 双击舞台切换：适应窗口 ↔ 1:1（小图则切 2.5×）。
    pub fn toggle_double_click_zoom(&mut self) {
        let Some(fit) = self.stage_fit_scale() else {
            return;
        };
        if (self.zoom - 1.0).abs() < 1e-3 {
            if fit < 0.85 {
                self.zoom = 0.0;
            } else {
                self.zoom = 2.5;
            }
        } else {
            self.zoom = 1.0;
        }
        self.pan = (0.0, 0.0);
    }

    /// 放大并居中当前选中的主体检测框（`Z` 键与舞台底栏「聚焦主体」按钮共用）。
    pub fn center_on_active_subject(&mut self) -> bool {
        let Some(container) = self.stage_viewport_size else {
            return false;
        };
        let Some(entry) = self.active_entry() else {
            return false;
        };
        let Some(sub) = entry.active_subject() else {
            self.notice = Some(("当前图片没有可聚焦的主体框".to_string(), false));
            return false;
        };
        let natural = (f64::from(entry.orig_dims.0), f64::from(entry.orig_dims.1));
        let fit = preview_fit(container, natural);
        let bbox = (
            f64::from(sub.bbox.x1),
            f64::from(sub.bbox.y1),
            f64::from(sub.bbox.x2),
            f64::from(sub.bbox.y2),
        );
        let Some((next_zoom, next_pan)) = subject_center_transform(bbox, natural, container, fit)
        else {
            return false;
        };
        self.zoom = next_zoom;
        self.pan = next_pan;
        true
    }

    /// 切换识别模型模式（`自动` / `BirdTrace` / `BioCLIP 2`）；若已有当前图片则立即原地重认。
    pub fn set_classifier_mode(&mut self, mode: ClassifierMode, cx: &mut Context<Self>) {
        if mode == ClassifierMode::BirdTraceOnly && !self.birdtrace_available {
            self.notice = Some((
                "未检测到 models/birdtrace.onnx 或 birdtrace_map.json，无法切换至 BirdTrace".to_string(),
                true,
            ));
            cx.notify();
            return;
        }
        if self.classifier_mode == mode {
            return;
        }
        self.classifier_mode = mode;
        self.notice = Some((
            format!("识别模型已切为 {}", classifier_mode_label(mode)),
            false,
        ));
        cx.notify();
        if self.active_id.is_some() {
            cx.spawn(async move |weak, async_cx| {
                let _ = async_cx.update(|cx| {
                    if let Some(session) = weak.upgrade() {
                        crate::state::engine_ops::re_recognize_active(session, cx);
                    }
                });
            })
            .detach();
        }
    }

    /// 切换当前查看的历史条目，并复位视图缩放与未完成的拖拽框选。
    pub fn select_entry(&mut self, id: u64) {
        if self.entries.iter().any(|e| e.id == id) {
            self.active_id = Some(id);
            self.reset_view();
            self.region_drag_start = None;
            self.region_drag_current = None;
            self.region_bbox_pending = None;
            self.notice = None;
        }
    }

    /// 将新条目插入历史头部并激活，超出容量上限的淘汰项纹理入队待释放。
    pub fn push_entry(&mut self, entry: QuickIdentifyEntry) {
        let id = entry.id;
        let evicted = push_capped_front(&mut self.entries, entry, MAX_QUICK_IDENTIFY_HISTORY);
        for old in evicted {
            self.pending_drop_images.push(old.preview_image);
            self.pending_drop_images.push(old.thumb_image);
        }
        self.active_id = Some(id);
        self.reset_view();
        self.region_drag_start = None;
        self.region_drag_current = None;
        self.region_bbox_pending = None;
    }

    /// 移除指定历史条目并回收纹理。
    pub fn remove_entry(&mut self, id: u64) {
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return;
        };
        let removed = self.entries.remove(pos);
        self.pending_drop_images.push(removed.preview_image);
        self.pending_drop_images.push(removed.thumb_image);
        if self.active_id == Some(id) {
            self.active_id = self
                .entries
                .get(pos)
                .or_else(|| self.entries.last())
                .map(|e| e.id);
            self.region_drag_start = None;
            self.region_drag_current = None;
            self.region_bbox_pending = None;
        }
    }

    /// 清空全部临时历史并回收纹理。
    pub fn clear_history(&mut self) {
        for entry in self.entries.drain(..) {
            self.pending_drop_images.push(entry.preview_image);
            self.pending_drop_images.push(entry.thumb_image);
        }
        self.active_id = None;
        self.region_drag_start = None;
        self.region_drag_current = None;
        self.region_bbox_pending = None;
        self.notice = None;
    }

    /// 在拥有 `Window` 的 `render` 阶段释放待淘汰 GPU 纹理，防止内存泄漏。
    pub fn flush_dropped_images(&mut self, window: &mut Window, cx: &mut App) {
        if self.pending_drop_images.is_empty() {
            return;
        }
        for img in self.pending_drop_images.drain(..) {
            cx.drop_image(img, Some(window));
        }
    }

    /// 编程式或 UI 切换临时识别地区（保持 `SelectState` 同步，不改写全局 `AppConfig`）。
    pub fn set_region(&mut self, region: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.region != region {
            self.region = region.to_string();
        }
        let target: SharedString = region.to_string().into();
        self.region_select.update(cx, |sel, cx| {
            sel.set_selected_value(&target, window, cx);
        });
    }

    /// Esc 处理：若正在拖拽或处于手动框选模式先退出框选；否则关闭弹窗并归还主焦点。
    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.region_drag_start.is_some() || self.region_bbox_pending.is_some() {
            self.region_drag_start = None;
            self.region_drag_current = None;
            self.region_bbox_pending = None;
            self.notice = Some(("已取消当前框选".to_string(), false));
            cx.notify();
            return;
        }
        if self.region_select_mode {
            self.region_select_mode = false;
            self.notice = Some(("已退出手动框选模式".to_string(), false));
            cx.notify();
            return;
        }
        self.close_dialog(window, cx);
    }

    /// 关闭快速识图弹窗并归还键盘焦点给主浏览器。
    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.parent.clone();
        cx.spawn_in(window, async move |_weak, async_cx| {
            let _ = async_cx.update(|window, cx| {
                let Some(app) = parent.upgrade() else {
                    return;
                };
                let focus = app.update(cx, |state, cx| {
                    state.active_dialog = None;
                    cx.notify();
                    state.focus_handle.clone()
                });
                if let Some(handle) = focus {
                    window.on_next_frame(move |window, cx| handle.focus(window, cx));
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::dynamic_image_to_render_image;

    #[test]
    fn test_dynamic_image_to_render_image_swaps_rb_to_bgra_and_scales_long_edge() {
        let rgb = image::RgbImage::from_pixel(320, 160, image::Rgb([210, 80, 30]));
        let dyn_img = image::DynamicImage::ImageRgb8(rgb);
        let render = dynamic_image_to_render_image(&dyn_img, 160);
        let size = render.size(0);
        assert_eq!(u32::from(size.width), 160);
        assert_eq!(u32::from(size.height), 80);
        let bytes = render.as_bytes(0).expect("BGRA bytes");
        // BGRA8: B=30, G=80, R=210, A=255
        assert!(bytes[0] <= 35 && bytes[2] >= 200 && bytes[3] == 255);
    }
}
