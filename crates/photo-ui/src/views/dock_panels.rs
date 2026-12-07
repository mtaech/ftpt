//! gpui-kit Dock 工作区：左右边栏的停靠实现（可拖宽 / 可折叠）。
//!
//! 用官方 Dock 组件（DockArea + DockSkin）搭工作区：
//! - 左停靠区：文件树 / 批量操作（dock 自己的标签栏，替代原来的自绘 TabBar）
//! - 中央：当前主视图（网格 / 预览 / 幻灯片 / 统计）
//! - 右停靠区：信息 / 调整 / 校核 / 保存（默认激活「信息」，由 `right_panel::components::rp_shell` 统一全高滚动与内边距）
//!
//! 边缘拖宽、折叠显隐、宽度持久化都由 dock 负责；set_locked(true) 只锁重排，
//! 不锁拖宽——照片工具不需要把面板拖来拖去，但需要能拉宽左栏看长目录名。

use gpui_kit::component::dock::{
    BasePanel, DockArea, DockLayout, DockPlacement, DockSkin, InsertTarget, NodeId, Panel,
    PanelControl, PanelEvent, PanelId, PaneRef, panel_handle,
};
use gpui_kit::component::v_flex;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Subscription, Window, div, prelude::*, px,
};

use crate::state::engine_ops::{
    copy_preview_state_fingerprint, defer_entity_action, schedule_copy_preview_refresh,
};
use crate::state::{AppState, ViewMode};
use crate::views::{
    render_adjustments_tab, render_batch_ops_tab, render_copy_panel, render_file_tree_tab,
    render_filter_bar, render_info_tab, render_photo_grid, render_photo_preview, render_slideshow,
    render_source_bar, render_stats_view, render_subject_review_panel,
};

/// Dock 面板种类：决定 panel_name（持久化标识）、标签名与内容。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DockPanelKind {
    FileTree,
    BatchOps,
    Info,
    Adjustments,
    /// 群鸟多主体校核台（§6.3 / §6.5）
    SubjectReview,
    /// 「保存到电脑」（方案 C 右端；T6）
    Copy,
    Center,
}

impl DockPanelKind {
    /// 持久化标识：一旦发布不要改（dock 布局按名字找面板）。
    fn panel_name(self) -> &'static str {
        match self {
            Self::FileTree => "PhotoFileTree",
            Self::BatchOps => "PhotoBatchOps",
            Self::Info => "PhotoInfo",
            Self::Adjustments => "PhotoAdjustments",
            Self::SubjectReview => "PhotoSubjectReview",
            Self::Copy => "PhotoCopy",
            Self::Center => "PhotoCenter",
        }
    }

    /// 从持久化标识反查面板种类。
    fn from_panel_name(name: &str) -> Option<Self> {
        match name {
            "PhotoFileTree" => Some(Self::FileTree),
            "PhotoBatchOps" => Some(Self::BatchOps),
            "PhotoInfo" => Some(Self::Info),
            "PhotoAdjustments" => Some(Self::Adjustments),
            "PhotoSubjectReview" => Some(Self::SubjectReview),
            "PhotoCopy" => Some(Self::Copy),
            "PhotoCenter" => Some(Self::Center),
            _ => None,
        }
    }

    /// 静态标签名；中央面板没有固定名字（跟当前视图走）。
    fn static_label(self) -> Option<&'static str> {
        match self {
            Self::FileTree => Some("文件树"),
            Self::BatchOps => Some("批量操作"),
            Self::Info => Some("信息"),
            Self::Adjustments => Some("调整"),
            Self::SubjectReview => Some("校核"),
            Self::Copy => Some("保存"),
            Self::Center => None,
        }
    }
}

/// 视图模式 → 中文名（中央面板标题用）。
fn view_label(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Grid => "网格",
        ViewMode::Preview => "预览",
        ViewMode::Slideshow => "幻灯片",
        ViewMode::Stats => "统计",
    }
}

/// 一个停靠面板：持有 AppState 实体，AppState 一 notify 就重绘。
///
/// 面板内容复用 views 里的纯渲染函数（render_*_tab / render_photo_grid …），
/// 通过 Entity::update 拿到 &mut Context<AppState>，因此原来的
/// cx.listener(...) 交互照常工作。
pub struct DockPanel {
    app: Entity<AppState>,
    kind: DockPanelKind,
    focus_handle: FocusHandle,
    /// 观察 AppState 的订阅；drop 即取消，必须持有。
    _app_subscription: Subscription,
}

impl DockPanel {
    /// 建面板实体；cx 是父级 AppState 的上下文（构造期间用）。
    pub fn new(
        app: Entity<AppState>,
        kind: DockPanelKind,
        cx: &mut Context<AppState>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let subscription = cx.observe(&app, |_, _, cx| cx.notify());
            Self {
                app,
                kind,
                focus_handle: cx.focus_handle(),
                _app_subscription: subscription,
            }
        })
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.kind {
            DockPanelKind::FileTree => self.app.update(cx, |state, cx| {
                v_flex()
                    .w_full()
                    .p_2p5()
                    .child(render_file_tree_tab(state, cx))
                    .into_any_element()
            }),
            DockPanelKind::BatchOps => self.app.update(cx, |state, cx| {
                v_flex()
                    .w_full()
                    .p_2p5()
                    .child(render_batch_ops_tab(state, cx))
                    .into_any_element()
            }),
            DockPanelKind::Info => self.app.update(cx, |state, cx| {
                let meta = state.primary_selected_meta().cloned();
                v_flex()
                    .size_full()
                    .min_h(px(0.))
                    .child(render_info_tab(state, meta.as_ref(), cx))
                    .into_any_element()
            }),
            DockPanelKind::Adjustments => self.app.update(cx, |state, cx| {
                let meta = state.primary_selected_meta().cloned();
                v_flex()
                    .size_full()
                    .min_h(px(0.))
                    .child(render_adjustments_tab(state, meta.as_ref(), window, cx))
                    .into_any_element()
            }),
            DockPanelKind::SubjectReview => self.app.update(cx, |state, cx| {
                v_flex()
                    .size_full()
                    .min_h(px(0.))
                    .child(render_subject_review_panel(state, window, cx))
                    .into_any_element()
            }),
            DockPanelKind::Copy => {
                // 指纹比较（纯内存哈希，零 stat）与 `CopyDraft.preview_fingerprint` 共享去重状态；
                // 指纹变化时把后台异步刷新排到本轮 effect 之后，绝不阻塞主线程渲染。
                self.app.update(cx, |state, cx| {
                    let fingerprint = copy_preview_state_fingerprint(state);
                    if state.copy.preview_fingerprint != Some(fingerprint) {
                        let entity = cx.entity().clone();
                        defer_entity_action(cx, entity, |entity, cx| {
                            schedule_copy_preview_refresh(entity, false, cx);
                        });
                    }
                    v_flex()
                        .size_full()
                        .min_h(px(0.))
                        .child(render_copy_panel(state, cx))
                        .into_any_element()
                })
            }
            DockPanelKind::Center => self.app.update(cx, |state, cx| {
                let is_grid = state.view_mode == ViewMode::Grid;
                // 来源栏必须在筛选栏之上（方案 C）：先回答「我在哪、看什么范围」，
                // 再回答「筛选什么」。空态（未打开目录）没有可导航位置，不画来源栏。
                let source_bar = (is_grid && state.current_dir.is_some())
                    .then(|| render_source_bar(state, cx).into_any_element());
                let filter_bar =
                    is_grid.then(|| render_filter_bar(state, window, cx).into_any_element());
                v_flex()
                    .size_full()
                    .overflow_hidden()
                    .children(source_bar)
                    .children(filter_bar)
                    .child(match state.view_mode {
                        ViewMode::Grid => render_photo_grid(state, window, cx).into_any_element(),
                        ViewMode::Preview => {
                            render_photo_preview(state, window, cx).into_any_element()
                        }
                        ViewMode::Slideshow => {
                            render_slideshow(state, window, cx).into_any_element()
                        }
                        ViewMode::Stats => render_stats_view(state, window, cx).into_any_element(),
                    })
                    .into_any_element()
            }),
        }
    }
}

impl EventEmitter<PanelEvent> for DockPanel {}

impl Focusable for DockPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for DockPanel {
    fn panel_name(&self) -> &'static str {
        self.kind.panel_name()
    }

    /// 不允许关闭：左右栏用显隐（Ctrl+[ / Ctrl+]）控制，关掉面板会把内容弄丢。
    fn closable(&self, _cx: &App) -> bool {
        false
    }

    /// 不允许整组缩放：照片工具没有"某个栏占满全屏"的用法。
    fn zoomable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for DockPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        self.kind.static_label().map(SharedString::from)
    }

    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match self.kind.static_label() {
            Some(label) => label.to_string(),
            None => {
                let state = self.app.read(cx);
                format!(
                    "{} {} 张",
                    view_label(state.view_mode),
                    state.display_order.len()
                )
            }
        };
        div().text_xs().child(text)
    }

    /// 不要缩放按钮 / 省略号菜单：标题栏右侧只留 dock 自带的折叠按钮。
    fn zoom_control(&self, _cx: &App) -> Option<PanelControl> {
        None
    }

    /// 内边距由各面板自身负责（左栏 `p_2p5`、右栏由 `rp_shell` 内滚区统一 `px_3 py_2p5`），免得与 dock 叠成两层。
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }

    /// 中央主工作区由顶栏视图切换器直接控制，不绘制冗余的 Dock 标题条。
    fn title_bar(&self, _cx: &App) -> bool {
        self.kind != DockPanelKind::Center
    }
}

impl Render for DockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 熄灯模式（L）：左右停靠区随之淡出，中央主视图不动——
        // 淡出的是「侧栏」而不是整块 DockArea（后者会把照片一起淡掉）。
        let dim = self.kind != DockPanelKind::Center && self.app.read(cx).lights_out;
        crate::theme::lights_out(self.render_body(window, cx), dim)
    }
}

/// 建整个工作区的 DockArea：中央主视图 + 左右停靠区。
///
/// 初始宽度取自配置（200–480），之后由用户拖边缘改，事件里回写配置。
pub fn create_dock(
    app: Entity<AppState>,
    left_width: f32,
    right_width: f32,
    window: &mut Window,
    cx: &mut Context<AppState>,
) -> Entity<DockArea> {
    let (area, _skin) = DockSkin::dock_area("photo-ui-dock", Some(1), window, cx);

    let file_tree = DockPanel::new(app.clone(), DockPanelKind::FileTree, cx);
    let batch_ops = DockPanel::new(app.clone(), DockPanelKind::BatchOps, cx);
    let info = DockPanel::new(app.clone(), DockPanelKind::Info, cx);
    let adjustments = DockPanel::new(app.clone(), DockPanelKind::Adjustments, cx);
    let subject_review = DockPanel::new(app.clone(), DockPanelKind::SubjectReview, cx);
    let copy = DockPanel::new(app.clone(), DockPanelKind::Copy, cx);
    let center = DockPanel::new(app, DockPanelKind::Center, cx);

    let left = DockLayout::tabs()
        .panel_view(panel_handle(file_tree), cx)
        .panel_view(panel_handle(batch_ops), cx);
    // 右栏 4 tab 保持 2 字短名（信息 / 调整 / 校核 / 保存）；默认停在「信息」（Q1=A）。
    let right = DockLayout::tabs()
        .panel_view(panel_handle(info), cx)
        .panel_view(panel_handle(adjustments), cx)
        .panel_view(panel_handle(subject_review), cx)
        .panel_view(panel_handle(copy), cx)
        .active_index(0);
    let center_layout = DockLayout::tabs().panel_view(panel_handle(center), cx);

    area.update(cx, |area, cx| {
        area.set_center(center_layout, window, cx);
        area.set_dock(DockPlacement::Left, left, window, cx);
        area.set_dock(DockPlacement::Right, right, window, cx);
        area.set_dock_size(DockPlacement::Left, px(left_width), window, cx);
        area.set_dock_size(DockPlacement::Right, px(right_width), window, cx);
        // 锁重排：只保留拖宽与折叠，避免误拖把面板挪走
        area.set_locked(true, window, cx);
    });

    area
}

/// 查询右侧停靠区当前激活的面板种类（无右停靠区或为空时返回 `None`）。
pub fn active_right_panel(dock: &Entity<DockArea>, cx: &App) -> Option<DockPanelKind> {
    let area = dock.read(cx);
    let tree = area.layout(DockPlacement::Right)?;
    for id in tree.panels() {
        let Some(node) = tree.find_panel_node(id) else {
            continue;
        };
        if let Some(PaneRef::Tabs { panels, active_ix }) =
            tree.find_node(node).map(|n| n.kind())
        {
            let active_id = panels
                .get(active_ix)
                .copied()
                .or_else(|| panels.first().copied())?;
            let name = area.panel(active_id)?.panel_name(cx);
            return DockPanelKind::from_panel_name(name);
        }
    }
    None
}

/// 尝试把某个 `panel_name` 的面板切到前台（来源栏「保存到电脑…」按钮用）。
///
/// 为什么不是「按名字激活」的一等 API：gpui-kit 0.6.1 的 `DockArea` 只公开
/// `layout()`（只读 PaneTree）、`panel(PanelId)`（按已拿到的 id 查）与 `move_panel`；
/// `groups` 与 `PaneTree::set_active` 都不在公开面上，没有 `activate_panel(name)`。
/// `InsertTarget::Tabs { activate: true }` 是文档化的激活语义，而同区域 move 等于
/// detach + 原位重插：面板不会收到 `on_removed`、`ix` 传回它当前下标所以标签顺序不变。
/// 找不到面板返回 false，调用方据此退回「状态栏说明」；本就在前台返回 true 且不做编辑。
pub fn activate_panel(
    dock: &Entity<DockArea>,
    kind: DockPanelKind,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let panel_name = kind.panel_name();
    // 只读地找：目标 PanelId、它所在 tab 组的 NodeId、组内下标 / 当前激活下标 / 组内数量
    let found: Option<(PanelId, NodeId, usize, usize, usize)> = {
        let area = dock.read(cx);
        let mut hit = None;
        for placement in [
            DockPlacement::Left,
            DockPlacement::Right,
            DockPlacement::Bottom,
            DockPlacement::Center,
        ] {
            let Some(tree) = area.layout(placement) else {
                continue;
            };
            for id in tree.panels() {
                if area.panel(id).map(|p| p.panel_name(cx)) != Some(panel_name) {
                    continue;
                }
                let Some(node) = tree.find_panel_node(id) else {
                    continue;
                };
                if let Some(PaneRef::Tabs { panels, active_ix }) =
                    tree.find_node(node).map(|n| n.kind())
                {
                    let ix = panels.iter().position(|p| *p == id).unwrap_or(0);
                    hit = Some((id, node, ix, active_ix, panels.len()));
                }
                break;
            }
            if hit.is_some() {
                break;
            }
        }
        hit
    };
    let Some((panel, node, ix, active_ix, group_len)) = found else {
        return false;
    };
    // 已经在前台 / 组里只有它一个：什么都不用做（也避免每次点击都做一次布局编辑）
    if ix == active_ix || group_len <= 1 {
        return true;
    }
    dock.update(cx, |area, cx| {
        area.move_panel(
            panel,
            InsertTarget::Tabs {
                node,
                ix: Some(ix),
                activate: true,
            },
            window,
            cx,
        );
    });
    true
}
