//! 双区视觉系统与主题令牌（Modern Birding & Wildlife · Dual-Zone Chromatic Architecture）。
//!
//! 双区色彩职责：
//! - **Zone A 照片画布区**（网格底板 / 单图舞台 / 幻灯片 / 裁片框 / 导入审阅）：
//!   严格保持 `chroma = 0`（`R == G == B`）校准中性灰（Dark `#121212` / Light `#EAEAEA`
//!   + 四档固定暗房灰阶），确保羽色判断零同时对比色偏；
//! - **Zone B 工作台壳体区**（顶栏 / 侧栏 / 检查器 / 状态栏 / 鸟种名录 / 弹窗）：
//!   暗色锚定深岩暗房（Obsidian Slate），浅色锚定自然史宣纸石纹（Archival Herbarium），
//!   强调色（默认林苔 `#4e7a5b`）仅驱动主动作、选中描边、进度条与焦点环。

pub mod material;
pub mod scheme;

use std::rc::Rc;

use gpui_kit::component::theme::{Theme, ThemeConfig, ThemeConfigColors, ThemeMode};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::{
    AnyElement, App, BoxShadow, Div, ElementId, Hsla, InteractiveElement, IntoElement,
    ParentElement, Pixels, Rgba, SharedString, Styled, TestSupportExt as _, Window, div, hsla, px,
};

pub use scheme::{ACCENT_PRESETS, AccentPreset, DEFAULT_ACCENT, Scheme};

/// 全系统统一发丝边框宽度（`0.5px`）。
pub const BORDER_WIDTH: Pixels = px(0.5);

// ── Zone A 校准中性画布常量（严格 chroma = 0，R == G == B） ──
pub const CANVAS_DARK_BG: Rgba = const_rgb(0x121212);
pub const CANVAS_LIGHT_BG: Rgba = const_rgb(0xeaeaea);
pub const CANVAS_DARK_WELL: Rgba = const_rgb(0x191919);
pub const CANVAS_LIGHT_WELL: Rgba = const_rgb(0xdfdfdf);
pub const CANVAS_DIM_BG: Rgba = const_rgb(0x0b0b0b);
pub const CANVAS_DIM_WELL: Rgba = const_rgb(0x121212);
pub const CANVAS_BLACKOUT_BG: Rgba = const_rgb(0x000000);
pub const CANVAS_BLACKOUT_WELL: Rgba = const_rgb(0x050505);

// ── 摄影五色标与兼容领域色常量（去饱和，亮暗统一） ──
pub const COLOR_LABEL_RED: Rgba = const_rgb(0xd45753);
pub const COLOR_LABEL_YELLOW: Rgba = const_rgb(0xc98e24);
pub const COLOR_LABEL_GREEN: Rgba = const_rgb(0x4c9e66);
pub const COLOR_LABEL_BLUE: Rgba = const_rgb(0x4e80ce);
pub const COLOR_LABEL_PURPLE: Rgba = const_rgb(0x8a6fcf);

pub const COLOR_PICK: Rgba = const_rgb(0x469e6b);
pub const COLOR_REJECT: Rgba = const_rgb(0xd45b56);
pub const COLOR_RATING: Rgba = const_rgb(0xe0a33a);
pub const COLOR_FOCUS: Rgba = const_rgb(0xe0a43e);

/// 亮/暗自适应语义状态色表（所有视图统一从此取色，禁止各处硬编码彩虹杂色）。
#[derive(Debug, Clone, Copy)]
pub struct SemanticColors {
    /// 入选 Pick（Dark `#469E6B` / Light `#2D7A4E`）
    pub pick: Hsla,
    /// 淘汰 Reject（Dark `#D45B56` / Light `#B83B37`）
    pub reject: Hsla,
    /// 评分星级 Rating（Dark `#E0A33A` / Light `#B97E18`）
    pub rating: Hsla,
    /// 待复核 Review（Dark `#D8963A` / Light `#B4741A`）
    pub review: Hsla,
    /// 已核验 Verified（Dark `#469E6B` / Light `#2D7A4E`）
    pub verified: Hsla,
    /// 选中主体检测框描边（跟随当前主题强调色）
    pub bbox_selected: Hsla,
    /// 未选中已确认主体检测框描边
    pub bbox_unselected: Hsla,
    /// 未选中待复核主体检测框描边
    pub bbox_review: Hsla,
    /// 未识别主体检测框描边
    pub bbox_unrecognized: Hsla,
    /// 相机 AF 对焦点光学准星描边
    pub af_reticle: Hsla,
    /// SD/CF 可移动存储卡只读提示（琥珀色）
    pub removable_amber: Hsla,
}

/// 根据明暗模式与当前强调色构建语义色表（纯函数，便于单测）。
pub fn semantic_colors_for(dark: bool, primary: Hsla) -> SemanticColors {
    if dark {
        let verified = hex_to_hsla(const_rgb(0x469e6b));
        let review = hex_to_hsla(const_rgb(0xd8963a));
        SemanticColors {
            pick: verified,
            reject: hex_to_hsla(const_rgb(0xd45b56)),
            rating: hex_to_hsla(const_rgb(0xe0a33a)),
            review,
            verified,
            bbox_selected: primary,
            bbox_unselected: verified,
            bbox_review: review,
            bbox_unrecognized: gpui_kit::rgba(0xffff_ff8c).into(),
            af_reticle: hex_to_hsla(const_rgb(0xe0a43e)),
            removable_amber: review,
        }
    } else {
        let verified = hex_to_hsla(const_rgb(0x2d7a4e));
        let review = hex_to_hsla(const_rgb(0xb4741a));
        SemanticColors {
            pick: verified,
            reject: hex_to_hsla(const_rgb(0xb83b37)),
            rating: hex_to_hsla(const_rgb(0xb97e18)),
            review,
            verified,
            bbox_selected: primary,
            bbox_unselected: verified,
            bbox_review: review,
            bbox_unrecognized: gpui_kit::rgba(0xffff_ffa6).into(),
            af_reticle: hex_to_hsla(const_rgb(0xb57812)),
            removable_amber: review,
        }
    }
}

/// 读取当前主题下的权威语义状态色表。
pub fn semantic_colors(cx: &App) -> SemanticColors {
    semantic_colors_for(is_dark(cx), cx.theme().primary)
}

pub const fn const_rgb(hex: u32) -> Rgba {
    let r = ((hex >> 16) & 0xff) as f32 / 255.0;
    let g = ((hex >> 8) & 0xff) as f32 / 255.0;
    let b = (hex & 0xff) as f32 / 255.0;
    Rgba { r, g, b, a: 1.0 }
}

pub fn hex_to_hsla(color: impl Into<Hsla>) -> Hsla {
    color.into()
}

pub fn hex_to_hsla_alpha(color: impl Into<Hsla>, a: f32) -> Hsla {
    let mut hsla = color.into();
    hsla.a = a;
    hsla
}

/// hex（#rrggbb / rrggbb）→ 不透明 Rgba；非法回退默认 seed。
pub fn hex_to_rgba(hex: &str) -> Rgba {
    let argb = material::argb_from_hex(hex)
        .unwrap_or_else(|| material::argb_from_hex(DEFAULT_ACCENT).expect("默认 seed 必须合法"));
    const_rgb(argb & 0x00ff_ffff)
}

/// 该颜色上是否应使用深色前景（Rec.601 亮度阈值）。
/// 设置页与显示浮层色块上的对勾靠它决定画黑勾还是白勾。
pub fn prefers_dark_ink(hex: &str) -> bool {
    let c = hex_to_rgba(hex);
    0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 0.6
}

// ── seed 解析 ──

/// 解析 seed：非法 / 缺失回退默认林苔（`#4e7a5b`），统一小写 `#rrggbb`。
pub fn resolve_seed(seed_hex: Option<&str>) -> String {
    seed_hex
        .and_then(photo_config::normalize_accent_hex)
        .unwrap_or_else(|| DEFAULT_ACCENT.to_string())
}

/// 解析字体家族：非法 / 缺失回退系统默认 UI 字体（`.SystemUIFont`）。
pub fn resolve_font(font: Option<&str>) -> SharedString {
    match font.map(str::trim) {
        Some(f) if !f.is_empty() && f != "System" && f != "默认" && f != ".SystemUIFont" => {
            SharedString::from(f.to_string())
        }
        _ => SharedString::from(".SystemUIFont"),
    }
}

// ── 令牌映射 ──

/// 少写一百多遍 `Some(SharedString::from(..))`；字段名由编译器校验。
macro_rules! theme_colors {
    ($($field:ident: $value:expr),* $(,)?) => {{
        let mut colors = ThemeConfigColors::default();
        $(colors.$field = Some(SharedString::from($value));)*
        colors
    }};
}

/// 由 seed + 明暗模式构建一份 gpui-component 主题配置。
pub fn theme_config(seed_hex: &str, dark: bool) -> ThemeConfig {
    theme_config_with_font(seed_hex, dark, None)
}

/// 由 seed + 明暗模式 + 可选全局字体构建一份 gpui-component 主题配置。
pub fn theme_config_with_font(
    seed_hex: &str,
    dark: bool,
    font_family: Option<&str>,
) -> ThemeConfig {
    let seed = material::argb_from_hex(seed_hex)
        .unwrap_or_else(|| material::argb_from_hex(DEFAULT_ACCENT).expect("默认 seed 必须合法"));
    let s = Scheme::from_seed(seed, dark);

    // ── Zone B 壳体表面阶梯（Dark Obsidian Slate / Light Archival Herbarium） ──
    // 严格锚定低彩度矿物深岩与宣纸石纹，不被任何强调色污染变浊。
    let (
        background,
        chrome,
        list_bg,
        popover,
        muted,
        secondary,
        secondary_hover,
        secondary_active,
        surface_hover,
        surface_head,
        tab_track,
        surface_even,
        foreground,
        muted_foreground,
        border,
        row_border,
        input,
        window_border,
        scrollbar_thumb,
        scrollbar_thumb_hover,
        switch_bg,
        switch_thumb,
        slider_bar,
    ) = if dark {
        (
            "#151716", // background
            "#1a1d1c", // title_bar / sidebar / status_bar
            "#1a1d1c", // list / table / accordion / button
            "#202423", // popover / card / elevated
            "#202423", // muted / group_box / skeleton
            "#202423", // secondary
            "#272c2a", // secondary_hover
            "#2e3532", // secondary_active
            "#272c2a", // hover / accent surface
            "#181b1a", // list_head / table_head
            "#121413", // tab_bar / segmented inset track
            "#1c201f", // list_even / table_even
            "#ecefed", // foreground
            "#959e99", // muted_foreground
            "#282d2b", // border
            "#222725", // table_row_border
            "#363d3a", // input border
            "#282d2b", // window_border
            "#3c4440", // scrollbar_thumb
            "#505a55", // scrollbar_thumb_hover
            "#343b38", // switch_bg
            "#ecefed", // switch_thumb
            "#303734", // slider_bar
        )
    } else {
        (
            "#f2f1ec", // background
            "#f9f8f4", // title_bar / sidebar / status_bar
            "#f9f8f4", // list / table / accordion
            "#ffffff", // popover / card / elevated
            "#eae8e1", // muted / group_box / skeleton
            "#f2f1ec", // secondary
            "#e8e6df", // secondary_hover
            "#dddbd2", // secondary_active
            "#e8e6df", // hover / accent surface
            "#f2f1ec", // list_head / table_head
            "#eae8e1", // tab_bar / segmented inset track
            "#f6f5f0", // list_even / table_even
            "#1f2220", // foreground
            "#636864", // muted_foreground
            "#dcdad2", // border
            "#e5e3db", // table_row_border
            "#c5c2b8", // input border
            "#d1cec4", // window_border
            "#c2bfb5", // scrollbar_thumb
            "#9f9c92", // scrollbar_thumb_hover
            "#cbc8be", // switch_bg
            "#ffffff", // switch_thumb
            "#d6d3ca", // slider_bar
        )
    };

    // ── Accent 一族（自然主题色 / 极简墨白 / 自定义 seed） ──
    let primary = s.primary();
    let primary_foreground = s.on_primary();
    let primary_hover = s.primary_hover();
    let primary_active = s.primary_active();
    // 选中容器使用柔和半透明强调色叠在壳体底面（Dark 14% / Light 10%）
    let selection = format!("{}{}", primary, if dark { "24" } else { "1a" });

    let (danger, danger_fg) = s.danger();
    let (success, success_fg) = s.success();
    let (warning, warning_fg) = s.warning();
    let (info, info_fg) = s.info();

    let transparent = "#00000000";
    let overlay = if dark { "#0a0b0bad" } else { "#1416146b" };

    let (chart_1, chart_2, chart_3, chart_4, chart_5) = if dark {
        ("#e0a33a", "#469e6b", "#66bcc9", "#8a6fcf", "#d45b56")
    } else {
        ("#b97e18", "#2d7a4e", "#1f6b78", "#7459b8", "#b83b37")
    };

    let colors = theme_colors! {
        background: background,
        foreground: foreground,
        sidebar: chrome,
        sidebar_foreground: foreground,
        sidebar_border: border,
        sidebar_accent: surface_hover,
        sidebar_accent_foreground: foreground,
        sidebar_primary: primary.clone(),
        sidebar_primary_foreground: primary_foreground.clone(),
        title_bar: chrome,
        title_bar_border: border,
        status_bar: chrome,
        status_bar_border: border,
        popover: popover,
        popover_foreground: foreground,
        list: list_bg,
        list_head: surface_head,
        list_hover: surface_hover,
        list_even: surface_even,
        table: list_bg,
        table_head: surface_head,
        table_head_foreground: muted_foreground,
        table_foot: surface_head,
        table_foot_foreground: muted_foreground,
        table_hover: surface_hover,
        table_even: surface_even,
        table_row_border: row_border,
        accordion: list_bg,
        button: popover,
        button_foreground: foreground,
        button_hover: surface_hover,
        button_active: secondary_active,
        muted: muted,
        muted_foreground: muted_foreground,
        secondary: secondary,
        secondary_foreground: foreground,
        secondary_hover: secondary_hover,
        secondary_active: secondary_active,
        accent: surface_hover,
        accent_foreground: foreground,
        group_box: muted,
        group_box_foreground: foreground,
        group_box_title_foreground: muted_foreground,
        description_list_label: surface_head,
        description_list_label_foreground: foreground,
        skeleton: muted,
        border: border,
        input: input,
        window_border: window_border,
        drag_border: primary.clone(),
        tab: transparent,
        tab_foreground: muted_foreground,
        tab_active: popover,
        tab_active_foreground: foreground,
        tab_bar: tab_track,
        tab_bar_segmented: popover,
        switch: switch_bg,
        switch_thumb: switch_thumb,
        slider_bar: slider_bar,
        slider_thumb: primary.clone(),
        scrollbar: transparent,
        scrollbar_thumb: scrollbar_thumb,
        scrollbar_thumb_hover: scrollbar_thumb_hover,
        caret: primary.clone(),
        link: primary.clone(),
        link_hover: primary_hover.clone(),
        link_active: primary_active.clone(),
        progress_bar: primary.clone(),
        ring: primary.clone(),
        overlay: overlay,
        primary: primary.clone(),
        primary_foreground: primary_foreground.clone(),
        primary_hover: primary_hover.clone(),
        primary_active: primary_active.clone(),
        button_primary: primary.clone(),
        button_primary_foreground: primary_foreground.clone(),
        button_primary_hover: primary_hover.clone(),
        button_primary_active: primary_active.clone(),
        selection: selection.clone(),
        list_active: selection.clone(),
        list_active_border: primary.clone(),
        table_active: selection.clone(),
        table_active_border: primary.clone(),
        drop_target: selection,
        button_secondary: secondary,
        button_secondary_foreground: foreground,
        button_secondary_hover: secondary_hover,
        button_secondary_active: secondary_active,
        danger: danger,
        danger_foreground: danger_fg,
        button_danger: danger,
        button_danger_foreground: danger_fg,
        success: success,
        success_foreground: success_fg,
        button_success: success,
        button_success_foreground: success_fg,
        warning: warning,
        warning_foreground: warning_fg,
        button_warning: warning,
        button_warning_foreground: warning_fg,
        info: info,
        info_foreground: info_fg,
        button_info: info,
        button_info_foreground: info_fg,
        chart_1: chart_1,
        chart_2: chart_2,
        chart_3: chart_3,
        chart_4: chart_4,
        chart_5: chart_5,
        chart_bullish: success,
        chart_bearish: danger,
    };

    let font_val = resolve_font(font_family);

    let mut config = ThemeConfig::default();
    config.is_default = false;
    config.name = SharedString::from(if dark {
        "深岩暗房"
    } else {
        "标本宣纸"
    });
    config.mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    config.font_family = Some(font_val);
    config.font_size = Some(14.0);
    // 现代极简桌面圆角：控件 4px，顶层浮层/弹窗 6px；全局表面平铺无阴影
    config.radius = Some(4);
    config.radius_lg = Some(6);
    config.shadow = Some(false);
    config.colors = colors;
    config
}

/// 应用主题：重建亮 / 暗两套配置并切到指定模式，应用全局主题色与字体。
///
/// window 为 None 时（启动早期）仍会 refresh_windows，保证无窗口路径也能生效。
pub fn apply(
    seed_hex: Option<&str>,
    dark: bool,
    font_family: Option<&str>,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let seed = resolve_seed(seed_hex);
    let light = theme_config_with_font(&seed, false, font_family);
    let dark_config = theme_config_with_font(&seed, true, font_family);
    let font_val = resolve_font(font_family);
    {
        let theme = Theme::global_mut(cx);
        theme.light_theme = Rc::new(light);
        theme.dark_theme = Rc::new(dark_config);
        theme.font_family = font_val;
    }
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);
    cx.refresh_windows();
}

/// 当前是否为暗色（读 gpui 全局主题，避免与配置不同步时误判）。
pub fn is_dark(cx: &App) -> bool {
    Theme::global(cx).mode.is_dark()
}

// ── 共享样式 helper（视图只认这几个入口） ──

/// 面板卡片底：抬升内容面（Dark `#202423` / Light `#FFFFFF`）。
pub fn card_surface(cx: &App) -> Hsla {
    cx.theme().popover
}

/// 关灯模式档位（对标 Lightroom Classic `L` 键三态循环）。
///
/// 采用覆盖四周壳体的纯黑暗房幕布（black scrim）而非低不透明度淡出，
/// 确保亮色与暗色主题下都真正压黑、零透底、零布局重排，并支持鼠标悬停该区临时唤醒。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightsOutMode {
    /// 正常（关灯关闭）
    #[default]
    Off,
    /// 暗光（Lights Dim）：四周黑幕压暗，隐约可见轮廓
    Dim,
    /// 全黑关灯（Lights Out）：四周纯黑完全隔绝，只留照片本身
    Blackout,
}

impl LightsOutMode {
    /// 按 `L` 键或点顶栏按钮时的三态循环：正常 → 暗光 → 全黑关灯 → 正常。
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Dim,
            Self::Dim => Self::Blackout,
            Self::Blackout => Self::Off,
        }
    }

    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// 四周停靠壳体叠加纯黑幕布的不透明度。
    /// 浅色主题下底面更亮，暗光档提高遮光强度至 `0.90` 以对齐深色暗房体感；全黑档统一 `1.0`。
    pub const fn scrim_alpha(self, dark_theme: bool) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Dim => {
                if dark_theme {
                    0.82
                } else {
                    0.90
                }
            }
            Self::Blackout => 1.0,
        }
    }

    /// 浮于照片画布之上的悬浮 HUD（如预览工具条、幻灯片控制条）在不透明度上的退让值：
    /// 悬浮元素不叠加黑幕以免在照片上压出黑块，而是淡出并在悬停时恢复 `1.0`。
    pub const fn floating_hud_opacity(self) -> f32 {
        match self {
            Self::Off => 1.0,
            Self::Dim => 0.18,
            Self::Blackout => 0.0,
        }
    }

    /// 档位短名（顶栏浮标与显示 Popover 用）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Dim => "暗光",
            Self::Blackout => "全黑",
        }
    }

    /// 切档时画布顶部浮标提示主标题与快捷键提示（零中点 `·`）。
    pub const fn toast_parts(self) -> (&'static str, &'static str) {
        match self {
            Self::Dim => ("暗光模式", "L 切全黑 / Esc 退出"),
            Self::Blackout => ("全黑关灯", "L 恢复 / Esc 退出"),
            Self::Off => ("已退出关灯", "正常界面"),
        }
    }

    /// 状态栏同步文案（零中点 `·`）。
    pub const fn status_text(self) -> &'static str {
        match self {
            Self::Dim => "暗光模式（再按 L 切全黑 / Esc 退出）",
            Self::Blackout => "全黑关灯（再按 L 恢复 / Esc 退出）",
            Self::Off => "已退出关灯模式",
        }
    }

    /// 顶栏光圈按钮悬停提示文案。
    pub const fn tooltip_text(self) -> &'static str {
        match self {
            Self::Off => "关灯模式：按 L 循环 正常 / 暗光 / 全黑",
            Self::Dim => "当前：暗光模式（再按 L 进全黑 / Esc 退出）",
            Self::Blackout => "当前：全黑关灯（再按 L 恢复 / Esc 退出）",
        }
    }
}

/// 生成盖在单个壳体区之上的纯黑暗房遮罩层：
/// - 使用 `HitboxBehavior::Normal`（不调用 `.occlude()`），点击与滚轮可穿透到下方真实控件；
/// - 绘制于该区所有子元素之后，确保即使内部有 `.occlude()` 子控件（如 Dock 标签栏工具条）也不会打断悬停唤醒；
/// - 鼠标移入时通过 `.hover(|s| s.opacity(0.0))` 立刻清晰显现（Hover Peek）。
pub fn lights_out_overlay(id: impl Into<ElementId>, alpha: f32) -> impl IntoElement {
    let scrim = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: alpha.clamp(0.0, 1.0),
    };
    div()
        .id(id)
        .test_support()
        .absolute()
        .inset_0()
        .bg(scrim)
        .hover(|s| s.opacity(0.0))
}

/// 关灯模式（横向整条壳体包装器）：用于标题栏、顶栏、状态栏、筛选动作栏、胶片条、对比条等。
///
/// 保持 `.w_full().flex_shrink_0()` 与原布局完全一致，零重排；
/// `suppress` 为 `true` 时（如顶栏「显示」浮层打开或检索输入框持焦）自动揭幕，避免盲操作。
pub fn lights_out_chrome<E: IntoElement>(
    id: impl Into<ElementId>,
    el: E,
    mode: LightsOutMode,
    suppress: bool,
    dark_theme: bool,
) -> AnyElement {
    if !mode.is_active() || suppress {
        return el.into_any_element();
    }
    let alpha = mode.scrim_alpha(dark_theme);
    div()
        .relative()
        .w_full()
        .flex_shrink_0()
        .child(el)
        .child(lights_out_overlay(id, alpha))
        .into_any_element()
}

/// 关灯模式（浮于照片上的 HUD 包装器）：用于单图底部悬浮工具条、幻灯片悬浮栏、对比窗格角标。
///
/// 暗光态淡至 `0.18`、全黑态完全隐去 `0.0`，不压黑块遮挡照片；鼠标移入时立即恢复 `1.0`。
pub fn lights_out_floating<E: IntoElement>(
    id: impl Into<ElementId>,
    el: E,
    mode: LightsOutMode,
) -> AnyElement {
    if !mode.is_active() {
        return el.into_any_element();
    }
    div()
        .id(id)
        .test_support()
        .opacity(mode.floating_hud_opacity())
        .hover(|s| s.opacity(1.0))
        .child(el)
        .into_any_element()
}

/// Zone A 照片画布（网格 / 导入 / 单图 / 幻灯片）的成套对比度令牌。
///
/// 严格保证 `FollowTheme` 与固定暗房四档均为校准中性灰阶（`FollowTheme` 严格 `R == G == B`），
/// 彻底隔离 Zone B 壳体的低彩度矿物/宣纸色调，避免羽色产生同时对比色偏。
#[derive(Debug, Clone, Copy)]
pub struct ViewingCanvasStyle {
    pub bg: Hsla,
    pub is_light: bool,
    pub ink: Hsla,
    pub ink_muted: Hsla,
    pub tile_well: Hsla,
    pub hover_border: Hsla,
    pub accent: Hsla,
    pub accent_fg: Hsla,
    pub checkbox_unchecked_bg: Hsla,
    pub checkbox_unchecked_border: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub badge_warning: Hsla,
    pub badge_danger: Hsla,
    pub hud_bg: Hsla,
    pub hud_border: Hsla,
}

/// 纯函数：解析指定档位与明暗模式下的 Zone A 画布背景色（便于单测校验 `R == G == B`）。
pub fn viewing_background_rgba(bg: photo_config::ViewingBackground, dark: bool) -> Rgba {
    match bg.rgb() {
        Some(rgb) => const_rgb(rgb),
        None => {
            if dark {
                CANVAS_DARK_BG
            } else {
                CANVAS_LIGHT_BG
            }
        }
    }
}

/// Zone A 画布背景：把配置里的档位翻成校准画布底色（网格 / 导入 / 单图 / 幻灯片共用）。
/// `FollowTheme` 严格零彩度（Dark `#121212` / Light `#EAEAEA`）；其余四档为固定中性灰阶。
pub fn viewing_background_color(bg: photo_config::ViewingBackground, cx: &App) -> Hsla {
    hex_to_hsla(viewing_background_rgba(bg, is_dark(cx)))
}

/// 计算 Zone A 照片画布在当前主题与背景档位下的全套对比度样式。
pub fn viewing_canvas_style(bg: photo_config::ViewingBackground, cx: &App) -> ViewingCanvasStyle {
    let theme = cx.theme();
    let dark = is_dark(cx);
    let canvas_bg = viewing_background_color(bg, cx);
    let badge_warning: Hsla = gpui_kit::rgba(0xe5ae_4eff).into();
    let badge_danger: Hsla = gpui_kit::rgba(0xe676_6eff).into();

    if bg == photo_config::ViewingBackground::FollowTheme {
        if !dark {
            return ViewingCanvasStyle {
                bg: canvas_bg,
                is_light: true,
                ink: hex_to_hsla(const_rgb(0x1c1c1c)),
                ink_muted: hex_to_hsla(const_rgb(0x5e5e5e)),
                tile_well: hex_to_hsla(CANVAS_LIGHT_WELL),
                hover_border: gpui_kit::rgba(0x0000_0038).into(),
                accent: theme.primary,
                accent_fg: theme.primary_foreground,
                checkbox_unchecked_bg: theme.popover.opacity(0.94),
                checkbox_unchecked_border: gpui_kit::rgba(0x0000_0048).into(),
                warning: theme.warning,
                danger: theme.danger,
                badge_warning,
                badge_danger,
                hud_bg: theme.popover.opacity(0.94),
                hud_border: theme.border,
            };
        }

        return ViewingCanvasStyle {
            bg: canvas_bg,
            is_light: false,
            ink: hex_to_hsla(const_rgb(0xececec)),
            ink_muted: hex_to_hsla(const_rgb(0x9a9a9a)),
            tile_well: hex_to_hsla(CANVAS_DARK_WELL),
            hover_border: gpui_kit::rgba(0xffff_ff55).into(),
            accent: theme.primary,
            accent_fg: theme.primary_foreground,
            checkbox_unchecked_bg: gpui_kit::rgba(0x1010_10b8).into(),
            checkbox_unchecked_border: gpui_kit::rgba(0xffff_ff88).into(),
            warning: theme.warning,
            danger: theme.danger,
            badge_warning,
            badge_danger,
            hud_bg: gpui_kit::rgba(0x1517_16eb).into(),
            hud_border: gpui_kit::rgba(0xffff_ff24).into(),
        };
    }

    let (ink, ink_muted, tile_well) = match bg {
        photo_config::ViewingBackground::Gray18 => (
            hex_to_hsla(const_rgb(0xffffff)),
            hex_to_hsla(const_rgb(0xe4e4e8)),
            hex_to_hsla(const_rgb(0x6c6c6c)),
        ),
        photo_config::ViewingBackground::Black => (
            hex_to_hsla(const_rgb(0xededef)),
            hex_to_hsla(const_rgb(0x98989e)),
            hex_to_hsla(const_rgb(0x0a0a0a)),
        ),
        photo_config::ViewingBackground::Charcoal => (
            hex_to_hsla(const_rgb(0xededef)),
            hex_to_hsla(const_rgb(0x9898a0)),
            hex_to_hsla(const_rgb(0x191a20)),
        ),
        photo_config::ViewingBackground::MidGray => (
            hex_to_hsla(const_rgb(0xf0f0f2)),
            hex_to_hsla(const_rgb(0xb2b4bc)),
            hex_to_hsla(const_rgb(0x32353d)),
        ),
        photo_config::ViewingBackground::FollowTheme => unreachable!(),
    };

    let primary = theme.primary;
    let (accent, accent_fg): (Hsla, Hsla) = if primary.l < 0.30 && primary.s < 0.12 {
        (ink, gpui_kit::rgba(0x1414_16ff).into())
    } else if primary.l < 0.55 {
        (
            Hsla { l: 0.68, ..primary },
            gpui_kit::rgba(0x1414_16ff).into(),
        )
    } else {
        (primary, theme.primary_foreground)
    };

    let warning = if theme.warning.l < 0.55 {
        badge_warning
    } else {
        theme.warning
    };
    let danger = if theme.danger.l < 0.55 {
        badge_danger
    } else {
        theme.danger
    };

    ViewingCanvasStyle {
        bg: canvas_bg,
        is_light: false,
        ink,
        ink_muted,
        tile_well,
        hover_border: gpui_kit::rgba(0xffff_ff55).into(),
        accent,
        accent_fg,
        checkbox_unchecked_bg: gpui_kit::rgba(0x1010_10b8).into(),
        checkbox_unchecked_border: gpui_kit::rgba(0xffff_ff88).into(),
        warning,
        danger,
        badge_warning,
        badge_danger,
        hud_bg: gpui_kit::rgba(0x1517_16eb).into(),
        hud_border: gpui_kit::rgba(0xffff_ff24).into(),
    }
}

/// 纯函数：解析指定档位、关灯模式与明暗主题下的 Zone A 画布底色与槽位色 `(bg, tile_well)`。
/// 无论用户处于浅色主题还是中灰/18%灰画布，开启关灯后画布都会同步压入零彩度暗房深黑。
pub fn effective_viewing_canvas_rgba(
    bg: photo_config::ViewingBackground,
    mode: LightsOutMode,
    dark: bool,
) -> (Rgba, Rgba) {
    match mode {
        LightsOutMode::Off => {
            let canvas_bg = viewing_background_rgba(bg, dark);
            let well = match bg {
                photo_config::ViewingBackground::FollowTheme => {
                    if dark {
                        CANVAS_DARK_WELL
                    } else {
                        CANVAS_LIGHT_WELL
                    }
                }
                photo_config::ViewingBackground::Black => const_rgb(0x0a0a0a),
                photo_config::ViewingBackground::Charcoal => const_rgb(0x191a20),
                photo_config::ViewingBackground::MidGray => const_rgb(0x32353d),
                photo_config::ViewingBackground::Gray18 => const_rgb(0x6c6c6c),
            };
            (canvas_bg, well)
        }
        LightsOutMode::Dim => {
            if bg == photo_config::ViewingBackground::Black {
                (CANVAS_BLACKOUT_BG, const_rgb(0x080808))
            } else {
                (CANVAS_DIM_BG, CANVAS_DIM_WELL)
            }
        }
        LightsOutMode::Blackout => (CANVAS_BLACKOUT_BG, CANVAS_BLACKOUT_WELL),
    }
}

/// 根据关灯档位计算当前 Zone A 照片画布样式：
/// - `LightsOutMode::Off`：完全等同于 `viewing_canvas_style(bg, cx)`；
/// - `LightsOutMode::Dim`：同步压至零彩度暗房深黑（`#0B0B0B`，原本为纯黑则保持 `#000000`）；
/// - `LightsOutMode::Blackout`：同步压至纯黑 `#000000`，让照片浮于彻底黑暗之中。
pub fn viewing_canvas_style_for(
    bg: photo_config::ViewingBackground,
    mode: LightsOutMode,
    cx: &App,
) -> ViewingCanvasStyle {
    if !mode.is_active() {
        return viewing_canvas_style(bg, cx);
    }
    let dark = is_dark(cx);
    let (bg_rgba, well_rgba) = effective_viewing_canvas_rgba(bg, mode, dark);
    let theme = cx.theme();
    let badge_warning: Hsla = gpui_kit::rgba(0xe5ae_4eff).into();
    let badge_danger: Hsla = gpui_kit::rgba(0xe676_6eff).into();
    let (ink, ink_muted) = match mode {
        LightsOutMode::Blackout => (
            hex_to_hsla(const_rgb(0xc8c8cc)),
            hex_to_hsla(const_rgb(0x6e6e74)),
        ),
        LightsOutMode::Dim | LightsOutMode::Off => (
            hex_to_hsla(const_rgb(0xdcdce0)),
            hex_to_hsla(const_rgb(0x888890)),
        ),
    };
    let primary = theme.primary;
    let (accent, accent_fg): (Hsla, Hsla) = if primary.l < 0.30 && primary.s < 0.12 {
        (ink, gpui_kit::rgba(0x1414_16ff).into())
    } else if primary.l < 0.55 {
        (
            Hsla { l: 0.68, ..primary },
            gpui_kit::rgba(0x1414_16ff).into(),
        )
    } else {
        (primary, theme.primary_foreground)
    };
    let warning = if theme.warning.l < 0.55 {
        badge_warning
    } else {
        theme.warning
    };
    let danger = if theme.danger.l < 0.55 {
        badge_danger
    } else {
        theme.danger
    };

    ViewingCanvasStyle {
        bg: hex_to_hsla(bg_rgba),
        is_light: false,
        ink,
        ink_muted,
        tile_well: hex_to_hsla(well_rgba),
        hover_border: gpui_kit::rgba(0xffff_ff48).into(),
        accent,
        accent_fg,
        checkbox_unchecked_bg: gpui_kit::rgba(0x0c0c_0cb8).into(),
        checkbox_unchecked_border: gpui_kit::rgba(0xffff_ff78).into(),
        warning,
        danger,
        badge_warning,
        badge_danger,
        hud_bg: gpui_kit::rgba(0x1214_13eb).into(),
        hud_border: gpui_kit::rgba(0xffff_ff24).into(),
    }
}

/// 照片画布上的高可读前景色：`(主文字, 次级文字)`。
pub fn viewing_foreground(bg: photo_config::ViewingBackground, cx: &App) -> (Hsla, Hsla) {
    let style = viewing_canvas_style(bg, cx);
    (style.ink, style.ink_muted)
}

/// 面板卡片投影：平铺表面阶梯，不加卡片阴影。
pub fn panel_card_shadow(_cx: &App) -> Vec<BoxShadow> {
    Vec::new()
}

/// 侧栏边缘投影：0.5px 发丝边框分隔，不额外加阴影。
pub fn panel_edge_shadow(_cx: &App, _towards_left: bool) -> Vec<BoxShadow> {
    Vec::new()
}

/// 浮动 HUD 工具条阴影：预览/幻灯片悬浮控制条专用。
pub fn floating_toolbar_shadow(cx: &App) -> Vec<BoxShadow> {
    let dark = is_dark(cx);
    vec![
        BoxShadow::new(
            px(0.),
            px(6.),
            hsla(0., 0., 0., if dark { 0.40 } else { 0.20 }),
        )
        .blur_radius(px(18.)),
        BoxShadow::new(
            px(0.),
            px(2.),
            hsla(0., 0., 0., if dark { 0.24 } else { 0.10 }),
        )
        .blur_radius(px(6.)),
    ]
}

/// 顶层浮层投影：弹窗、显示快捷浮层与右键菜单专用。
pub fn overlay_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(14.), hsla(0., 0., 0., 0.36)).blur_radius(px(32.)),
        BoxShadow::new(px(0.), px(4.), hsla(0., 0., 0., 0.18)).blur_radius(px(10.)),
    ]
}

/// 面板卡片容器：全宽纵列 + 4px 圆角 + 0.5px 发丝边框（无阴影）。
pub fn panel_card(cx: &App) -> Div {
    let theme = Theme::global(cx);
    v_flex()
        .w_full()
        .rounded(theme.radius)
        .bg(card_surface(cx))
        .border(BORDER_WIDTH)
        .border_color(theme.border)
}

/// 面板分区：0.5px 柔和微细线 + 上间距。
pub fn section(cx: &App) -> Div {
    let theme = Theme::global(cx);
    v_flex()
        .w_full()
        .border_t(BORDER_WIDTH)
        .border_color(theme.border.opacity(0.6))
        .pt_3()
}

/// 面板第一段分区：与 section 同规格但不带顶线。
pub fn section_first(_cx: &App) -> Div {
    v_flex().w_full()
}

/// 面板内悬浮底。
pub fn element_hover(cx: &App) -> Hsla {
    cx.theme().accent
}

/// 面板内激活底。
pub fn element_active(cx: &App) -> Hsla {
    cx.theme().secondary_active
}

/// 选中底（accent 容器）。
pub fn element_selected(cx: &App) -> Hsla {
    cx.theme().selection
}

/// 当前目录行 accent 容器底。
pub fn accent_dim(cx: &App) -> Hsla {
    cx.theme().selection
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(hex: &str) -> (u8, u8, u8) {
        let r = u8::from_str_radix(&hex[1..3], 16).unwrap();
        let g = u8::from_str_radix(&hex[3..5], 16).unwrap();
        let b = u8::from_str_radix(&hex[5..7], 16).unwrap();
        (r, g, b)
    }

    fn relative_luminance(hex: &str) -> f64 {
        let (r, g, b) = rgb(hex);
        let lin = |c: u8| {
            let s = c as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast_ratio(a: &str, b: &str) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// 取一个已显式映射的令牌，用于断言颜色本身。
    fn field(config: &ThemeConfig, name: &str) -> String {
        let c = &config.colors;
        let value = match name {
            "background" => &c.background,
            "title_bar" => &c.title_bar,
            "sidebar" => &c.sidebar,
            "popover" => &c.popover,
            "list" => &c.list,
            "secondary" => &c.secondary,
            "secondary_hover" => &c.secondary_hover,
            "secondary_active" => &c.secondary_active,
            "border" => &c.border,
            "foreground" => &c.foreground,
            "muted_foreground" => &c.muted_foreground,
            "primary" => &c.primary,
            "primary_foreground" => &c.primary_foreground,
            "selection" => &c.selection,
            other => panic!("未知字段: {other}"),
        };
        value
            .clone()
            .expect("映射表里的令牌都应已显式设置")
            .to_string()
    }

    #[test]
    fn test_dual_zone_zone_b_surfaces_match_obsidian_and_herbarium() {
        let dark = theme_config(DEFAULT_ACCENT, true);
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(field(&dark, "background"), "#151716");
        assert_eq!(field(&dark, "title_bar"), "#1a1d1c");
        assert_eq!(field(&dark, "sidebar"), "#1a1d1c");
        assert_eq!(field(&dark, "popover"), "#202423");
        assert_eq!(field(&dark, "secondary"), "#202423");
        assert_eq!(field(&dark, "secondary_hover"), "#272c2a");
        assert_eq!(field(&dark, "secondary_active"), "#2e3532");
        assert_eq!(field(&dark, "border"), "#282d2b");
        assert_eq!(field(&dark, "foreground"), "#ecefed");
        assert_eq!(field(&dark, "muted_foreground"), "#959e99");

        let light = theme_config(DEFAULT_ACCENT, false);
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(field(&light, "background"), "#f2f1ec");
        assert_eq!(field(&light, "title_bar"), "#f9f8f4");
        assert_eq!(field(&light, "sidebar"), "#f9f8f4");
        assert_eq!(field(&light, "popover"), "#ffffff");
        assert_eq!(field(&light, "secondary"), "#f2f1ec");
        assert_eq!(field(&light, "secondary_hover"), "#e8e6df");
        assert_eq!(field(&light, "secondary_active"), "#dddbd2");
        assert_eq!(field(&light, "border"), "#dcdad2");
        assert_eq!(field(&light, "foreground"), "#1f2220");
        assert_eq!(field(&light, "muted_foreground"), "#636864");

        // 圆角与无全局阴影规格
        assert_eq!(light.radius, Some(4));
        assert_eq!(light.radius_lg, Some(6));
        assert_eq!(light.shadow, Some(false));
        assert_eq!(BORDER_WIDTH, px(0.5));
    }

    #[test]
    fn test_zone_a_canvas_strictly_achromatic_and_passes_luminance() {
        for dark in [false, true] {
            let bg = viewing_background_rgba(photo_config::ViewingBackground::FollowTheme, dark);
            assert!(
                (bg.r - bg.g).abs() < 1e-6 && (bg.g - bg.b).abs() < 1e-6,
                "Zone A FollowTheme 底色必须严格无彩 R==G==B (dark={dark}): {bg:?}"
            );
        }
        // Light FollowTheme = #EAEAEA (l > 0.85), Dark FollowTheme = #121212 (l < 0.1)
        let light_hsla: Hsla = CANVAS_LIGHT_BG.into();
        let dark_hsla: Hsla = CANVAS_DARK_BG.into();
        assert!(light_hsla.l > 0.85, "浅色画布亮度应 > 0.85: {}", light_hsla.l);
        assert!(dark_hsla.l < 0.1, "深色画布亮度应 < 0.10: {}", dark_hsla.l);

        for well in [CANVAS_DARK_WELL, CANVAS_LIGHT_WELL] {
            assert!((well.r - well.g).abs() < 1e-6 && (well.g - well.b).abs() < 1e-6);
        }
    }

    #[test]
    fn test_accent_seed_never_pollutes_zone_b_surfaces_and_keeps_wcag_contrast() {
        for preset in ACCENT_PRESETS {
            for dark in [false, true] {
                let c = theme_config(preset.hex, dark);
                // 无论哪种 seed，Zone B 壳体表面锚定不变（不发浑）
                assert_eq!(
                    field(&c, "background"),
                    if dark { "#151716" } else { "#f2f1ec" }
                );
                assert_eq!(
                    field(&c, "sidebar"),
                    if dark { "#1a1d1c" } else { "#f9f8f4" }
                );
                // 主按钮文字对比度 >= 4.5:1 (WCAG AA)
                let cr_primary =
                    contrast_ratio(&field(&c, "primary"), &field(&c, "primary_foreground"));
                assert!(
                    cr_primary >= 4.5,
                    "预设 {} (dark={dark}) 主按钮对比度不足: {cr_primary:.2}",
                    preset.name
                );
                // 正文与弱文本在侧栏底上的对比度 >= 4.5:1
                let cr_fg = contrast_ratio(&field(&c, "foreground"), &field(&c, "sidebar"));
                let cr_muted =
                    contrast_ratio(&field(&c, "muted_foreground"), &field(&c, "sidebar"));
                assert!(cr_fg >= 10.0, "正文对比度不足: {cr_fg:.2}");
                assert!(cr_muted >= 4.5, "次要文字对比度不足: {cr_muted:.2}");
            }
        }
    }

    #[test]
    fn test_mono_and_custom_blue_seeds_work_cleanly() {
        let mono_light = theme_config("#111111", false);
        assert!(rgb(&field(&mono_light, "primary")).0 < 60);
        assert!(rgb(&field(&mono_light, "primary_foreground")).0 > 200);
        let mono_dark = theme_config("#111111", true);
        assert!(rgb(&field(&mono_dark, "primary")).0 > 200);
        assert!(rgb(&field(&mono_dark, "primary_foreground")).0 < 60);

        let blue = theme_config("#3b82f6", false);
        let (r, _, b) = rgb(&field(&blue, "primary"));
        assert!(b > r, "蓝色自定义 seed 的主色应偏蓝");
    }

    #[test]
    fn test_semantic_colors_match_spec() {
        let primary = hex_to_hsla(const_rgb(0x7cb88e));
        let dark = semantic_colors_for(true, primary);
        let light = semantic_colors_for(false, primary);
        assert_eq!(dark.pick, hex_to_hsla(const_rgb(0x469e6b)));
        assert_eq!(dark.reject, hex_to_hsla(const_rgb(0xd45b56)));
        assert_eq!(dark.rating, hex_to_hsla(const_rgb(0xe0a33a)));
        assert_eq!(dark.review, hex_to_hsla(const_rgb(0xd8963a)));
        assert_eq!(dark.verified, hex_to_hsla(const_rgb(0x469e6b)));

        assert_eq!(light.pick, hex_to_hsla(const_rgb(0x2d7a4e)));
        assert_eq!(light.reject, hex_to_hsla(const_rgb(0xb83b37)));
        assert_eq!(light.rating, hex_to_hsla(const_rgb(0xb97e18)));
        assert_eq!(light.review, hex_to_hsla(const_rgb(0xb4741a)));
        assert_eq!(light.verified, hex_to_hsla(const_rgb(0x2d7a4e)));
    }

    #[test]
    fn test_hex_to_rgba_and_ink_choice() {
        let white = hex_to_rgba("#ffffff");
        assert!((white.r - 1.0).abs() < 1e-6 && (white.g - 1.0).abs() < 1e-6);
        assert!(prefers_dark_ink("#ffffff"), "白底应画黑勾");
        assert!(!prefers_dark_ink("#111111"), "黑底应画白勾");
        // 非法输入回退默认 seed，不 panic
        let fallback = hex_to_rgba("not-a-color");
        let default = hex_to_rgba(DEFAULT_ACCENT);
        assert!((fallback.r - default.r).abs() < 1e-6);
    }

    #[test]
    fn test_resolve_seed_falls_back_to_default() {
        assert_eq!(resolve_seed(None), DEFAULT_ACCENT);
        assert_eq!(resolve_seed(Some("not-a-color")), DEFAULT_ACCENT);
        assert_eq!(resolve_seed(Some("#3B82F6")), "#3b82f6");
    }

    #[test]
    fn test_all_accent_presets_build_valid_theme() {
        for p in ACCENT_PRESETS {
            for dark in [false, true] {
                let c = theme_config(p.hex, dark);
                for name in ["background", "popover", "list", "border", "primary"] {
                    let val = field(&c, name);
                    assert!(
                        val.starts_with('#'),
                        "预设 {} 的 {name} 应为合法 hex: {val}",
                        p.name
                    );
                }
            }
        }
    }

    #[test]
    fn test_resolve_font_and_theme_config() {
        assert_eq!(resolve_font(None).as_ref(), ".SystemUIFont");
        assert_eq!(resolve_font(Some("")).as_ref(), ".SystemUIFont");
        assert_eq!(resolve_font(Some("   ")).as_ref(), ".SystemUIFont");
        assert_eq!(resolve_font(Some("System")).as_ref(), ".SystemUIFont");
        assert_eq!(resolve_font(Some("默认")).as_ref(), ".SystemUIFont");
        assert_eq!(resolve_font(Some(".SystemUIFont")).as_ref(), ".SystemUIFont");
        assert_eq!(
            resolve_font(Some("Microsoft YaHei UI")).as_ref(),
            "Microsoft YaHei UI"
        );
        assert_eq!(resolve_font(Some("  PingFang SC  ")).as_ref(), "PingFang SC");

        let cfg = theme_config_with_font("#3B82F6", false, Some("Noto Sans CJK SC"));
        assert_eq!(
            cfg.font_family.as_deref().map(|s| s.as_ref()),
            Some("Noto Sans CJK SC")
        );

        let cfg_default = theme_config_with_font("#3B82F6", false, None);
        assert_eq!(
            cfg_default.font_family.as_deref().map(|s| s.as_ref()),
            Some(".SystemUIFont")
        );
    }

    #[test]
    fn test_lights_out_mode_cycle_and_scrim_contract() {
        assert_eq!(LightsOutMode::default(), LightsOutMode::Off);
        assert!(!LightsOutMode::Off.is_active());
        assert_eq!(LightsOutMode::Off.next(), LightsOutMode::Dim);
        assert!(LightsOutMode::Dim.is_active());
        assert_eq!(LightsOutMode::Dim.next(), LightsOutMode::Blackout);
        assert!(LightsOutMode::Blackout.is_active());
        assert_eq!(LightsOutMode::Blackout.next(), LightsOutMode::Off);

        // 遮光强度严格单调递增：Off(0) < Dim(暗0.82 / 亮0.86) < Blackout(1.0)
        assert_eq!(LightsOutMode::Off.scrim_alpha(true), 0.0);
        assert_eq!(LightsOutMode::Off.scrim_alpha(false), 0.0);
        assert!((LightsOutMode::Dim.scrim_alpha(true) - 0.82).abs() < 1e-6);
        assert!((LightsOutMode::Dim.scrim_alpha(false) - 0.90).abs() < 1e-6);
        assert_eq!(LightsOutMode::Blackout.scrim_alpha(true), 1.0);
        assert_eq!(LightsOutMode::Blackout.scrim_alpha(false), 1.0);

        // 悬浮 HUD 不压黑块：Off=1.0 -> Dim=0.18 -> Blackout=0.0
        assert_eq!(LightsOutMode::Off.floating_hud_opacity(), 1.0);
        assert!(LightsOutMode::Dim.floating_hud_opacity() < 0.25);
        assert_eq!(LightsOutMode::Blackout.floating_hud_opacity(), 0.0);

        // 所有面向用户的文案严禁包含中点 `·`
        for mode in [LightsOutMode::Off, LightsOutMode::Dim, LightsOutMode::Blackout] {
            let (title, hint) = mode.toast_parts();
            for text in [mode.label(), title, hint, mode.status_text(), mode.tooltip_text()] {
                assert!(!text.contains('·'), "关灯文案不应包含中点: {text}");
            }
        }
    }

    #[test]
    fn test_lights_out_canvas_syncs_to_achromatic_darkroom() {
        use photo_config::ViewingBackground as Vb;

        for bg in [Vb::FollowTheme, Vb::Black, Vb::Charcoal, Vb::MidGray, Vb::Gray18] {
            for dark in [false, true] {
                let (dim_bg, dim_well) = effective_viewing_canvas_rgba(bg, LightsOutMode::Dim, dark);
                assert!(
                    (dim_bg.r - dim_bg.g).abs() < 1e-6 && (dim_bg.g - dim_bg.b).abs() < 1e-6,
                    "暗光画布必须严格零彩度 R==G==B ({bg:?}, dark={dark}): {dim_bg:?}"
                );
                assert!(
                    (dim_well.r - dim_well.g).abs() < 1e-6 && (dim_well.g - dim_well.b).abs() < 1e-6,
                    "暗光槽位必须严格零彩度 R==G==B"
                );
                let dim_l = Hsla::from(dim_bg).l;
                assert!(dim_l < 0.06, "暗光态即使在浅色/18%灰下也必须压暗 ({bg:?}): l={dim_l}");
                if bg == Vb::Black {
                    assert_eq!(dim_bg, CANVAS_BLACKOUT_BG, "纯黑底在暗光态不应被提亮");
                }

                let (out_bg, out_well) =
                    effective_viewing_canvas_rgba(bg, LightsOutMode::Blackout, dark);
                assert_eq!(out_bg, CANVAS_BLACKOUT_BG, "全黑关灯画布必须纯黑 #000000");
                assert_eq!(out_well, CANVAS_BLACKOUT_WELL);
            }
        }
    }
}
