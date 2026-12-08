//! 双区配色方案（Modern Birding & Wildlife）：从一个 seed 色生成亮/暗两套强调色与语义状态色。
//!
//! 立场：
//! - **Zone B 壳体表面锚定深岩暗房 / 宣纸石纹**，绝不被强调色染浊；
//! - **Zone A 照片画布严格 `chroma = 0`（`R == G == B`）**，由 `theme::mod` 单独保证；
//! - **彩色只给 accent 一族**——主动作按钮、焦点环、选中描边、进度条、激活指示；
//! - 内置 3 套自然生态预设（林苔 / 翠羽 / 暖岩）采用手工精调高对比令牌，另有极简墨白（单色退化）
//!   及任意自定义 `#RRGGBB` seed 的 HCT 色调板生成。
//!
//! 本模块只产出 `#rrggbb` 字符串，不认识 gpui；令牌映射在 `theme::mod`。

use super::material::{self, Hct, TonalPalette};

/// 主题色预设：名字给设置页与显示浮层显示，hex 是 seed（小写 `#rrggbb`）。
pub struct AccentPreset {
    pub name: &'static str,
    pub hex: &'static str,
}

/// 主题色预设表。第一项为默认林苔 Moss，保留极简墨白单色选项。
pub const ACCENT_PRESETS: &[AccentPreset] = &[
    AccentPreset {
        name: "林苔",
        hex: "#4e7a5b",
    },
    AccentPreset {
        name: "翠羽",
        hex: "#2e7d8b",
    },
    AccentPreset {
        name: "暖岩",
        hex: "#b87d3b",
    },
    AccentPreset {
        name: "极简墨白",
        hex: "#111111",
    },
];

/// 默认 seed：林苔（Moss）。
pub const DEFAULT_ACCENT: &str = "#4e7a5b";

/// seed chroma 低于此值视为「无彩」，走单色强调。
const MONO_CHROMA_THRESHOLD: f64 = 8.0;
/// 自定义彩色 seed 的 chroma 区间：太淡看不见，太浓刺眼。
const ACCENT_CHROMA_MIN: f64 = 28.0;
const ACCENT_CHROMA_MAX: f64 = 48.0;

/// 精调自然预设的强调色表（对齐 `DESIGN_SYSTEM.md` §2.3，全量满足 WCAG AA >= 4.5:1）。
#[derive(Debug, Clone, Copy)]
struct CuratedAccent {
    primary: &'static str,
    on_primary: &'static str,
    hover: &'static str,
    active: &'static str,
    container: &'static str,
    on_container: &'static str,
}

const MOSS_DARK: CuratedAccent = CuratedAccent {
    primary: "#7cb88e",
    on_primary: "#0e1f14",
    hover: "#92c9a2",
    active: "#66a378",
    container: "#243429",
    on_container: "#dceee1",
};
const MOSS_LIGHT: CuratedAccent = CuratedAccent {
    primary: "#356645",
    on_primary: "#ffffff",
    hover: "#2b5439",
    active: "#21432d",
    container: "#e1ece4",
    on_container: "#14291b",
};

const KINGFISHER_DARK: CuratedAccent = CuratedAccent {
    primary: "#66bcc9",
    on_primary: "#091e22",
    hover: "#7ecbd6",
    active: "#4fa6b4",
    container: "#1f3236",
    on_container: "#d8eff2",
};
const KINGFISHER_LIGHT: CuratedAccent = CuratedAccent {
    primary: "#1f6b78",
    on_primary: "#ffffff",
    hover: "#185762",
    active: "#12454e",
    container: "#dcecef",
    on_container: "#0d2b30",
};

const OCHRE_DARK: CuratedAccent = CuratedAccent {
    primary: "#dba35c",
    on_primary: "#241606",
    hover: "#e6b574",
    active: "#c68e47",
    container: "#352c20",
    on_container: "#f4e5d2",
};
const OCHRE_LIGHT: CuratedAccent = CuratedAccent {
    primary: "#945f1f",
    on_primary: "#ffffff",
    hover: "#7b4e18",
    active: "#633e12",
    container: "#f1e6d8",
    on_container: "#301e08",
};

fn curated_accent(seed_argb: u32, dark: bool) -> Option<CuratedAccent> {
    match (seed_argb & 0x00ff_ffff, dark) {
        (0x004e_7a5b, true) => Some(MOSS_DARK),
        (0x004e_7a5b, false) => Some(MOSS_LIGHT),
        (0x002e_7d8b, true) => Some(KINGFISHER_DARK),
        (0x002e_7d8b, false) => Some(KINGFISHER_LIGHT),
        (0x00b8_7d3b, true) => Some(OCHRE_DARK),
        (0x00b8_7d3b, false) => Some(OCHRE_LIGHT),
        _ => None,
    }
}

/// accent 一族在某个明暗模式下的 HCT tone 取值（用于单色与自定义 hex seed）。
#[derive(Debug, Clone, Copy)]
struct AccentTones {
    primary: f64,
    on_primary: f64,
    hover: f64,
    active: f64,
    container: f64,
    on_container: f64,
}

/// 单色（墨白）强调：高对比纯黑/白。
const MONO_LIGHT: AccentTones = AccentTones {
    primary: 12.0,
    on_primary: 100.0,
    hover: 24.0,
    active: 5.0,
    container: 91.0,
    on_container: 12.0,
};
const MONO_DARK: AccentTones = AccentTones {
    primary: 94.0,
    on_primary: 10.0,
    hover: 100.0,
    active: 84.0,
    container: 22.0,
    on_container: 94.0,
};
/// 自定义彩色 seed 强调：兼顾暗房深岩与宣纸浅底的 WCAG AA 对比度。
const COLOR_LIGHT: AccentTones = AccentTones {
    primary: 38.0,
    on_primary: 100.0,
    hover: 32.0,
    active: 24.0,
    container: 90.0,
    on_container: 12.0,
};
const COLOR_DARK: AccentTones = AccentTones {
    primary: 74.0,
    on_primary: 12.0,
    hover: 82.0,
    active: 64.0,
    container: 24.0,
    on_container: 90.0,
};

/// 一套解析好的配色：纯中性板（chroma = 0）+ accent 板 + 可选精调自然预设 + 明暗模式。
#[derive(Debug, Clone)]
pub struct Scheme {
    neutral: TonalPalette,
    neutral_variant: TonalPalette,
    accent: TonalPalette,
    secondary: TonalPalette,
    curated: Option<CuratedAccent>,
    tones: AccentTones,
    dark: bool,
    mono: bool,
    seed: u32,
}

impl Scheme {
    /// 从 seed（ARGB）与明暗模式生成配色。
    pub fn from_seed(seed_argb: u32, dark: bool) -> Self {
        let hct = Hct::from_argb(seed_argb);
        let mono = hct.chroma() < MONO_CHROMA_THRESHOLD;
        let curated = curated_accent(seed_argb, dark);
        let (neutral_chroma, nv_chroma, secondary_chroma, accent_chroma) = if mono {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (
                0.0,
                0.0,
                6.0,
                hct.chroma().clamp(ACCENT_CHROMA_MIN, ACCENT_CHROMA_MAX),
            )
        };
        let tones = match (mono, dark) {
            (true, false) => MONO_LIGHT,
            (true, true) => MONO_DARK,
            (false, false) => COLOR_LIGHT,
            (false, true) => COLOR_DARK,
        };
        Self {
            neutral: TonalPalette::from_hue_and_chroma(hct.hue(), neutral_chroma),
            neutral_variant: TonalPalette::from_hue_and_chroma(hct.hue(), nv_chroma),
            accent: TonalPalette::from_hue_and_chroma(hct.hue(), accent_chroma),
            secondary: TonalPalette::from_hue_and_chroma(hct.hue(), secondary_chroma),
            curated,
            tones,
            dark,
            mono,
            seed: seed_argb,
        }
    }

    /// 是否走单色强调。
    pub fn is_mono(&self) -> bool {
        self.mono
    }

    pub fn is_dark(&self) -> bool {
        self.dark
    }

    pub fn seed_argb(&self) -> u32 {
        self.seed
    }

    /// 中性色调（严格 chroma = 0 纯灰阶）→ `#rrggbb`
    pub fn n(&self, tone: f64) -> String {
        material::hex_from_argb(self.neutral.tone(tone))
    }

    /// 中性变体色调（严格 chroma = 0 纯灰阶）→ `#rrggbb`
    pub fn nv(&self, tone: f64) -> String {
        material::hex_from_argb(self.neutral_variant.tone(tone))
    }

    /// accent 主强调色调 → `#rrggbb`（单色时等于中性灰阶）
    pub fn p(&self, tone: f64) -> String {
        material::hex_from_argb(self.accent.tone(tone))
    }

    /// secondary 次强调色调 → `#rrggbb`
    pub fn s(&self, tone: f64) -> String {
        material::hex_from_argb(self.secondary.tone(tone))
    }

    pub fn primary(&self) -> String {
        self.curated
            .map(|c| c.primary.to_string())
            .unwrap_or_else(|| self.p(self.tones.primary))
    }
    pub fn on_primary(&self) -> String {
        self.curated
            .map(|c| c.on_primary.to_string())
            .unwrap_or_else(|| self.p(self.tones.on_primary))
    }
    pub fn primary_hover(&self) -> String {
        self.curated
            .map(|c| c.hover.to_string())
            .unwrap_or_else(|| self.p(self.tones.hover))
    }
    pub fn primary_active(&self) -> String {
        self.curated
            .map(|c| c.active.to_string())
            .unwrap_or_else(|| self.p(self.tones.active))
    }
    /// accent 容器（选中行 / 胶囊 / 高亮背景）
    pub fn primary_container(&self) -> String {
        self.curated
            .map(|c| c.container.to_string())
            .unwrap_or_else(|| self.p(self.tones.container))
    }
    pub fn on_primary_container(&self) -> String {
        self.curated
            .map(|c| c.on_container.to_string())
            .unwrap_or_else(|| self.p(self.tones.on_container))
    }

    pub fn secondary(&self) -> String {
        self.s(if self.dark { 80.0 } else { 40.0 })
    }
    pub fn on_secondary(&self) -> String {
        self.s(if self.dark { 20.0 } else { 100.0 })
    }
    pub fn secondary_container(&self) -> String {
        self.s(if self.dark { 24.0 } else { 90.0 })
    }
    pub fn on_secondary_container(&self) -> String {
        self.s(if self.dark { 90.0 } else { 10.0 })
    }

    /// 状态色（不随 seed 变，保持克制可辨）。返回 `(主色, 其上的文字)`。
    pub fn danger(&self) -> (&'static str, &'static str) {
        if self.dark {
            ("#e6766e", "#2a0b08")
        } else {
            ("#b83b37", "#ffffff")
        }
    }
    pub fn success(&self) -> (&'static str, &'static str) {
        if self.dark {
            ("#63c286", "#0b2415")
        } else {
            ("#2d7a4e", "#ffffff")
        }
    }
    pub fn warning(&self) -> (&'static str, &'static str) {
        if self.dark {
            ("#e5ae4e", "#261802")
        } else {
            ("#b4741a", "#ffffff")
        }
    }
    pub fn info(&self) -> (&'static str, &'static str) {
        if self.dark {
            ("#7eb2eb", "#04264d")
        } else {
            ("#225ca3", "#ffffff")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(hex: &str) -> u32 {
        material::argb_from_hex(hex).expect("测试 seed 必须是合法 hex")
    }

    #[test]
    fn test_monochrome_seed_is_monochrome() {
        let s = Scheme::from_seed(seed("#111111"), false);
        assert!(s.is_mono(), "近黑 seed 必须走单色强调");
        // 单色 accent 的各个 tone 都是纯灰：R=G=B
        for c in [s.primary(), s.primary_container(), s.on_primary()] {
            let r = u8::from_str_radix(&c[1..3], 16).unwrap();
            let g = u8::from_str_radix(&c[3..5], 16).unwrap();
            let b = u8::from_str_radix(&c[5..7], 16).unwrap();
            assert!(r == g && g == b, "单色 accent 应无彩: {c}");
        }
    }

    #[test]
    fn test_default_moss_seed_is_curated_green() {
        let dark = Scheme::from_seed(seed(DEFAULT_ACCENT), true);
        let light = Scheme::from_seed(seed(DEFAULT_ACCENT), false);
        assert!(!dark.is_mono() && !light.is_mono());
        assert_eq!(dark.primary(), "#7cb88e");
        assert_eq!(dark.on_primary(), "#0e1f14");
        assert_eq!(light.primary(), "#356645");
        assert_eq!(light.on_primary(), "#ffffff");
    }

    #[test]
    fn test_colorful_seed_keeps_hue_as_accent() {
        // 靛蓝自定义 seed：accent 主色应仍是蓝（B 通道最大），且不是灰
        let s = Scheme::from_seed(seed("#3b82f6"), false);
        assert!(!s.is_mono());
        let p = s.primary();
        let r = u8::from_str_radix(&p[1..3], 16).unwrap();
        let b = u8::from_str_radix(&p[5..7], 16).unwrap();
        assert!(b > r, "蓝色 seed 的主色应偏蓝: {p}");
    }

    #[test]
    fn test_neutral_ramp_is_monotonic() {
        // 纯中性板（Zone A 灰阶源）tone 越大越亮且 R=G=B
        let s = Scheme::from_seed(seed(DEFAULT_ACCENT), false);
        let mut prev = 0u32;
        for tone in [0.0, 10.0, 20.0, 40.0, 60.0, 80.0, 92.0, 100.0] {
            let c = s.n(tone);
            let r = u8::from_str_radix(&c[1..3], 16).unwrap() as u32;
            assert!(r >= prev, "tone {tone} 亮度回退: {c}");
            assert!(r == u8::from_str_radix(&c[3..5], 16).unwrap() as u32);
            assert!(r == u8::from_str_radix(&c[5..7], 16).unwrap() as u32);
            prev = r;
        }
        assert_eq!(s.n(100.0), "#ffffff");
        assert_eq!(s.n(0.0), "#000000");
    }

    #[test]
    fn test_light_and_dark_use_different_neutral_ends() {
        let light = Scheme::from_seed(seed("#111111"), false);
        let dark = Scheme::from_seed(seed("#111111"), true);
        let lum = |hex: &str| u8::from_str_radix(&hex[1..3], 16).unwrap();
        assert!(
            lum(&light.primary()) < 60,
            "亮色墨色应偏深: {}",
            light.primary()
        );
        assert!(
            lum(&dark.primary()) > 200,
            "暗色墨色应偏浅: {}",
            dark.primary()
        );
        assert!(light.is_mono() && dark.is_mono());
    }

    #[test]
    fn test_presets_are_valid_hex_and_unique() {
        let mut seen = std::collections::HashSet::new();
        assert_eq!(ACCENT_PRESETS.len(), 4, "应包含林苔/翠羽/暖岩/极简墨白四套预设");
        for p in ACCENT_PRESETS {
            assert!(
                material::argb_from_hex(p.hex).is_some(),
                "预设色非法: {} {}",
                p.name,
                p.hex
            );
            assert!(seen.insert(p.hex), "预设色重复: {}", p.hex);
        }
        assert_eq!(
            ACCENT_PRESETS[0].hex, DEFAULT_ACCENT,
            "第一个预设必须是默认林苔"
        );
        assert_eq!(DEFAULT_ACCENT, photo_config::DEFAULT_ACCENT_HEX);
    }

    #[test]
    fn test_status_colors_differ_by_mode() {
        let light = Scheme::from_seed(seed(DEFAULT_ACCENT), false);
        let dark = Scheme::from_seed(seed(DEFAULT_ACCENT), true);
        assert_ne!(light.danger().0, dark.danger().0);
        assert_ne!(light.success().0, dark.success().0);
        assert_ne!(light.warning().0, dark.warning().0);
    }
}
