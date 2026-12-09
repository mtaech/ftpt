//! 裁切与拉直（对标 Lightroom Crop & Straighten）纯逻辑模块。
//!
//! 不含 IO 与 GPUI 依赖：
//! - 参考线模式（8 态：`O` 循环，`Shift+O` 翻方向）与显隐策略（`H` 循环）；
//! - 画幅比例预设（原图/自由/1:1/4:5/5:7/2:3/4:3/16:9/16:10/2.39:1/自定义）；
//! - 舞台几何布局（未旋转留白基准，旋转过程零抖动）与手柄命中检测；
//! - 全套矢量构图参考线线段与黄金螺旋弧线采样生成器。

use photo_domain::CropParams;
use photo_engine::crop::CropHandle;

/// 构图参考线模式（`O` 键循环切换）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropGuideMode {
    #[default]
    RuleOfThirds,
    Grid,
    Diagonal,
    Triangle,
    GoldenRatio,
    GoldenSpiral,
    AspectRatios,
    Off,
}

impl CropGuideMode {
    pub const ALL: [Self; 8] = [
        Self::RuleOfThirds,
        Self::Grid,
        Self::Diagonal,
        Self::Triangle,
        Self::GoldenRatio,
        Self::GoldenSpiral,
        Self::AspectRatios,
        Self::Off,
    ];

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&m| m == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RuleOfThirds => "三分线",
            Self::Grid => "网格",
            Self::Diagonal => "对角线",
            Self::Triangle => "三角形",
            Self::GoldenRatio => "黄金比例",
            Self::GoldenSpiral => "黄金螺旋",
            Self::AspectRatios => "画幅参考",
            Self::Off => "无参考线",
        }
    }

    /// 是否支持 `Shift+O` 切换方向/象限。
    pub fn supports_orientation(self) -> bool {
        matches!(self, Self::Triangle | Self::GoldenSpiral)
    }
}

/// 裁切叠加参考线显隐策略（`H` 键循环）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropOverlayVisibility {
    /// 始终显示参考线
    #[default]
    Always,
    /// 仅在拖拽或悬停手柄时显示（LR 默认 Auto）
    Auto,
    /// 从不显示参考线（仅保留裁切框与遮罩）
    Never,
}

impl CropOverlayVisibility {
    pub fn next(self) -> Self {
        match self {
            Self::Always => Self::Auto,
            Self::Auto => Self::Never,
            Self::Never => Self::Always,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "常显",
            Self::Auto => "自动",
            Self::Never => "隐藏",
        }
    }
}

/// 画幅比例预设（对标 Lightroom Aspect Ratio）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectRatioPreset {
    Original,
    Free,
    R1x1,
    R4x5,
    R5x7,
    R2x3,
    R4x3,
    R16x9,
    R16x10,
    R239x100,
    Custom,
}

impl AspectRatioPreset {
    pub const SELECTABLE: [Self; 10] = [
        Self::Original,
        Self::Free,
        Self::R1x1,
        Self::R4x5,
        Self::R5x7,
        Self::R2x3,
        Self::R4x3,
        Self::R16x9,
        Self::R16x10,
        Self::R239x100,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "原图",
            Self::Free => "自由",
            Self::R1x1 => "1:1",
            Self::R4x5 => "4:5",
            Self::R5x7 => "5:7",
            Self::R2x3 => "2:3",
            Self::R4x3 => "4:3",
            Self::R16x9 => "16:9",
            Self::R16x10 => "16:10",
            Self::R239x100 => "2.39:1",
            Self::Custom => "自定义",
        }
    }

    /// 预设的标准比例（按原图当前横竖自适应方向；`Free` 返回 `None`）。
    pub fn target_ratio(self, oriented_w: u32, oriented_h: u32) -> Option<f32> {
        let base = match self {
            Self::Original => return None,
            Self::Free | Self::Custom => return None,
            Self::R1x1 => 1.0_f32,
            Self::R4x5 => 4.0 / 5.0,
            Self::R5x7 => 5.0 / 7.0,
            Self::R2x3 => 2.0 / 3.0,
            Self::R4x3 => 4.0 / 3.0,
            Self::R16x9 => 16.0 / 9.0,
            Self::R16x10 => 16.0 / 10.0,
            Self::R239x100 => 2.39,
        };
        if (base - 1.0).abs() < 1e-4 {
            return Some(1.0);
        }
        let is_landscape = oriented_w >= oriented_h;
        let long_short = if base > 1.0 { base } else { 1.0 / base };
        Some(if is_landscape {
            long_short
        } else {
            1.0 / long_short
        })
    }

    /// 根据当前 `CropParams` 反推命中的预设（横竖互换仍归属同一预设）。
    pub fn match_crop(crop: &CropParams, orig_w: u32, orig_h: u32) -> Self {
        if !crop.aspect_locked {
            return Self::Free;
        }
        let Some(r) = crop.aspect_ratio else {
            return Self::Original;
        };
        let (ow, oh) = crop.oriented_dimensions(orig_w, orig_h);
        let orig_r = (ow as f32 / oh.max(1) as f32).max(1e-4);
        if (r - orig_r).abs() < 2e-3 || (r - 1.0 / orig_r).abs() < 2e-3 {
            return Self::Original;
        }
        for preset in Self::SELECTABLE {
            if matches!(preset, Self::Original | Self::Free) {
                continue;
            }
            if let Some(pr) = preset.target_ratio(ow, oh)
                && ((r - pr).abs() < 5e-3 || (r - 1.0 / pr).abs() < 5e-3)
            {
                return preset;
            }
        }
        Self::Custom
    }
}

/// 裁切画布鼠标命中区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropHit {
    Handle(CropHandle),
    Inside,
    OutsideRotate,
}

/// 纯逻辑光标样式（由视图层映射到 GPUI `CursorStyle`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropCursor {
    Crosshair,
    Move,
    Rotate,
    NsResize,
    EwResize,
    NwseResize,
    NeswResize,
}

pub fn cursor_for_hit(hit: Option<CropHit>, straighten_active: bool) -> CropCursor {
    if straighten_active {
        return CropCursor::Crosshair;
    }
    match hit {
        None | Some(CropHit::OutsideRotate) => CropCursor::Rotate,
        Some(CropHit::Inside) => CropCursor::Move,
        Some(CropHit::Handle(h)) => match h {
            CropHandle::TopLeft | CropHandle::BottomRight => CropCursor::NwseResize,
            CropHandle::TopRight | CropHandle::BottomLeft => CropCursor::NeswResize,
            CropHandle::Top | CropHandle::Bottom => CropCursor::NsResize,
            CropHandle::Left | CropHandle::Right => CropCursor::EwResize,
        },
    }
}

/// 命中检测（视口局部坐标 `(mx, my)` 与裁切框 `(rx, ry, rw, rh)`）：
/// 角手柄 14px 半径优先，其次边手柄 10px 带宽，再次框内平移，框外一律触发旋转。
pub fn hit_test_crop_overlay(pos: (f64, f64), rect: (f64, f64, f64, f64)) -> CropHit {
    const CORNER_R: f64 = 14.0;
    const EDGE_R: f64 = 10.0;

    let (mx, my) = pos;
    let (x1, y1, w, h) = rect;
    let x2 = x1 + w;
    let y2 = y1 + h;

    let corners = [
        (CropHandle::TopLeft, x1, y1),
        (CropHandle::TopRight, x2, y1),
        (CropHandle::BottomRight, x2, y2),
        (CropHandle::BottomLeft, x1, y2),
    ];
    let mut best_corner: Option<(CropHandle, f64)> = None;
    for (handle, cx, cy) in corners {
        let d = (mx - cx).hypot(my - cy);
        if d <= CORNER_R && best_corner.is_none_or(|(_, bd)| d < bd) {
            best_corner = Some((handle, d));
        }
    }
    if let Some((handle, _)) = best_corner {
        return CropHit::Handle(handle);
    }

    let in_x = mx >= x1 - EDGE_R && mx <= x2 + EDGE_R;
    let in_y = my >= y1 - EDGE_R && my <= y2 + EDGE_R;
    if in_x && (my - y1).abs() <= EDGE_R {
        return CropHit::Handle(CropHandle::Top);
    }
    if in_x && (my - y2).abs() <= EDGE_R {
        return CropHit::Handle(CropHandle::Bottom);
    }
    if in_y && (mx - x1).abs() <= EDGE_R {
        return CropHit::Handle(CropHandle::Left);
    }
    if in_y && (mx - x2).abs() <= EDGE_R {
        return CropHit::Handle(CropHandle::Right);
    }

    if mx >= x1 && mx <= x2 && my >= y1 && my <= y2 {
        CropHit::Inside
    } else {
        CropHit::OutsideRotate
    }
}

/// 裁切画布拖拽状态机。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CropDragState {
    #[default]
    None,
    Handle {
        handle: CropHandle,
        start_pos: (f64, f64),
        start_crop: CropParams,
    },
    Move {
        start_pos: (f64, f64),
        start_crop: CropParams,
    },
    Rotate {
        center_pos: (f64, f64),
        start_pointer_angle: f64,
        start_crop: CropParams,
    },
    StraightenLine {
        start_pos: (f64, f64),
        end_pos: (f64, f64),
        start_crop: CropParams,
    },
}

impl CropDragState {
    pub fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn is_rotating(self) -> bool {
        matches!(self, Self::Rotate { .. } | Self::StraightenLine { .. })
    }
}

/// 裁切舞台几何布局（以未旋转朝向加 ~18% 留白为基准，常见小角拉直过程零跳变）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropStageLayout {
    pub center_x: f64,
    pub center_y: f64,
    pub oriented_w: f64,
    pub oriented_h: f64,
    pub rotated_bounds_w: f64,
    pub rotated_bounds_h: f64,
    pub stage_scale: f64,
}

impl CropStageLayout {
    pub fn compute(viewport: (f64, f64), orig_dims: (u32, u32), crop: &CropParams) -> Self {
        let vw = viewport.0.max(120.0);
        let vh = viewport.1.max(120.0);
        let pad_x = 36.0;
        let pad_top = 36.0;
        let pad_bottom = 68.0;
        let avail_w = (vw - pad_x * 2.0).max(40.0);
        let avail_h = (vh - pad_top - pad_bottom).max(40.0);

        let (ow_u, oh_u) = crop.oriented_dimensions(orig_dims.0, orig_dims.1);
        let ow = ow_u as f64;
        let oh = oh_u as f64;
        let base_scale = (avail_w / ow).min(avail_h / oh) * 0.82;

        let theta = (crop.angle as f64).to_radians();
        let bw = ow * theta.cos().abs() + oh * theta.sin().abs();
        let bh = ow * theta.sin().abs() + oh * theta.cos().abs();
        let max_fit_scale = (avail_w / bw.max(1.0)).min(avail_h / bh.max(1.0));
        let stage_scale = base_scale.min(max_fit_scale);

        Self {
            center_x: vw * 0.5,
            center_y: pad_top + avail_h * 0.5,
            oriented_w: ow,
            oriented_h: oh,
            rotated_bounds_w: bw,
            rotated_bounds_h: bh,
            stage_scale,
        }
    }

    /// 旋转后完整原图（外接矩形）在视口内的渲染矩形 `(x, y, w, h)`。
    pub fn rotated_image_rect_px(&self) -> (f64, f64, f64, f64) {
        let w = self.rotated_bounds_w * self.stage_scale;
        let h = self.rotated_bounds_h * self.stage_scale;
        (self.center_x - w * 0.5, self.center_y - h * 0.5, w, h)
    }

    /// 当前裁切框在视口内的像素矩形 `(x, y, w, h)`。
    pub fn crop_rect_px(&self, crop: &CropParams) -> (f64, f64, f64, f64) {
        let x1 = self.center_x + (crop.left as f64 - 0.5) * self.oriented_w * self.stage_scale;
        let y1 = self.center_y + (crop.top as f64 - 0.5) * self.oriented_h * self.stage_scale;
        let x2 = self.center_x + (crop.right as f64 - 0.5) * self.oriented_w * self.stage_scale;
        let y2 = self.center_y + (crop.bottom as f64 - 0.5) * self.oriented_h * self.stage_scale;
        (x1, y1, (x2 - x1).max(2.0), (y2 - y1).max(2.0))
    }

    /// 屏幕像素增量转换为定向后原图像素增量。
    pub fn screen_delta_to_image_px(&self, dx: f64, dy: f64) -> (f64, f64) {
        let s = self.stage_scale.max(1e-6);
        (dx / s, dy / s)
    }
}

/// 裁切编辑态左上角尺寸/比例/角度胶囊文案（严禁使用中点 `·`）。
pub fn format_crop_hud_status(crop: &CropParams, orig_w: u32, orig_h: u32) -> String {
    let (w, h) = crop.output_dimensions(orig_w, orig_h);
    let preset = AspectRatioPreset::match_crop(crop, orig_w, orig_h);
    let ratio_label = if preset == AspectRatioPreset::Custom {
        let r = w as f32 / h.max(1) as f32;
        format!("{r:.2}:1")
    } else {
        preset.label().to_string()
    };
    let angle = if crop.angle.abs() < 0.05 {
        "0.0°".to_string()
    } else {
        format!("{:+.1}°", crop.angle)
    };
    format!("{w} × {h} px   {ratio_label}   {angle}")
}

/// 一句话描述裁切参数（状态栏播报）。
pub fn describe_crop(crop: &CropParams, orig_w: u32, orig_h: u32) -> String {
    if crop.is_identity() {
        return "无裁切".to_string();
    }
    let (w, h) = crop.output_dimensions(orig_w, orig_h);
    let mut parts = vec![format!("{w}×{h}")];
    if crop.angle.abs() >= 0.05 {
        parts.push(format!("{:+.1}°", crop.angle));
    }
    if (crop.quarter_turns % 4) != 0 {
        parts.push(format!("{}°", (crop.quarter_turns % 4) as u32 * 90));
    }
    if crop.flip_h {
        parts.push("水平翻转".to_string());
    }
    if crop.flip_v {
        parts.push("垂直翻转".to_string());
    }
    parts.join(" ")
}

/// 生成裁切框内构图参考线线段集合（`((x1,y1), (x2,y2))`）。
pub fn guide_line_segments(
    rect: (f32, f32, f32, f32),
    mode: CropGuideMode,
    orientation: u8,
) -> Vec<((f32, f32), (f32, f32))> {
    let (x, y, w, h) = rect;
    if w <= 2.0 || h <= 2.0 {
        return Vec::new();
    }
    let mut segs = Vec::new();
    match mode {
        CropGuideMode::Off => {}
        CropGuideMode::RuleOfThirds => {
            for i in [1.0_f32, 2.0] {
                let vx = x + w * (i / 3.0);
                let hy = y + h * (i / 3.0);
                segs.push(((vx, y), (vx, y + h)));
                segs.push(((x, hy), (x + w, hy)));
            }
        }
        CropGuideMode::Grid => {
            for i in 1..6 {
                let t = i as f32 / 6.0;
                segs.push(((x + w * t, y), (x + w * t, y + h)));
                segs.push(((x, y + h * t), (x + w, y + h * t)));
            }
        }
        CropGuideMode::Diagonal => {
            segs.push(((x, y), (x + w, y + h)));
            segs.push(((x + w, y), (x, y + h)));
        }
        CropGuideMode::Triangle => {
            let (ax, ay, bx, by, c1, c2) = if orientation % 2 == 0 {
                (x, y, x + w, y + h, (x + w, y), (x, y + h))
            } else {
                (x, y + h, x + w, y, (x, y), (x + w, y + h))
            };
            segs.push(((ax, ay), (bx, by)));
            let dx = bx - ax;
            let dy = by - ay;
            let denom = dx * dx + dy * dy;
            if denom > 1e-4 {
                for (cx, cy) in [c1, c2] {
                    let t = ((cx - ax) * dx + (cy - ay) * dy) / denom;
                    let fx = ax + t * dx;
                    let fy = ay + t * dy;
                    segs.push(((cx, cy), (fx, fy)));
                }
            }
        }
        CropGuideMode::GoldenRatio => {
            const PHI_INV: f32 = 0.618_034;
            const COMP: f32 = 1.0 - PHI_INV;
            for t in [COMP, PHI_INV] {
                segs.push(((x + w * t, y), (x + w * t, y + h)));
                segs.push(((x, y + h * t), (x + w, y + h * t)));
            }
        }
        CropGuideMode::GoldenSpiral => {
            // 黄金螺旋辅助分隔线：与 golden_spiral_polyline 完全同构，先算标准方向再按 flip_x/flip_y 镜像
            let (mut rx, mut ry, mut rw, mut rh) = (x, y, w, h);
            let flip_x = (orientation & 1) != 0;
            let flip_y = (orientation & 2) != 0;
            let mirror = |px: f32, py: f32| -> (f32, f32) {
                (
                    if flip_x { x + (x + w - px) } else { px },
                    if flip_y { y + (y + h - py) } else { py },
                )
            };
            const PHI_INV: f32 = 0.618_034;
            for step in 0..7 {
                let dir = step % 4;
                let (sq_w, sq_h) = if dir % 2 == 0 {
                    (rw * PHI_INV, rh)
                } else {
                    (rw, rh * PHI_INV)
                };
                let (p1, p2) = match dir {
                    0 => {
                        let cut = rx + sq_w;
                        rx += sq_w;
                        rw -= sq_w;
                        ((cut, ry), (cut, ry + rh))
                    }
                    1 => {
                        let cut = ry + sq_h;
                        ry += sq_h;
                        rh -= sq_h;
                        ((rx, cut), (rx + rw, cut))
                    }
                    2 => {
                        let cut = rx + rw - sq_w;
                        rw -= sq_w;
                        ((cut, ry), (cut, ry + rh))
                    }
                    _ => {
                        let cut = ry + rh - sq_h;
                        rh -= sq_h;
                        ((rx, cut), (rx + rw, cut))
                    }
                };
                segs.push((mirror(p1.0, p1.1), mirror(p2.0, p2.1)));
            }
        }
        CropGuideMode::AspectRatios => {
            for target_r in [1.0_f32, 4.0 / 5.0, 16.0 / 9.0] {
                let cur_r = w / h;
                let (iw, ih) = if cur_r > target_r {
                    (h * target_r, h)
                } else {
                    (w, w / target_r)
                };
                if (iw - w).abs() < 2.0 && (ih - h).abs() < 2.0 {
                    continue;
                }
                let ix = x + (w - iw) * 0.5;
                let iy = y + (h - ih) * 0.5;
                segs.push(((ix, iy), (ix + iw, iy)));
                segs.push(((ix + iw, iy), (ix + iw, iy + ih)));
                segs.push(((ix + iw, iy + ih), (ix, iy + ih)));
                segs.push(((ix, iy + ih), (ix, iy)));
            }
        }
    }
    segs
}

/// 黄金螺旋四分之一椭圆弧段（以多段折线采样保证所有后端零 `arc_to` 兼容问题）。
pub fn golden_spiral_polyline(
    rect: (f32, f32, f32, f32),
    orientation: u8,
) -> Vec<(f32, f32)> {
    let (x, y, w, h) = rect;
    if w <= 2.0 || h <= 2.0 {
        return Vec::new();
    }
    const PHI_INV: f32 = 0.618_034;
    const STEPS_PER_ARC: usize = 16;
    let flip_x = (orientation & 1) != 0;
    let flip_y = (orientation & 2) != 0;
    let mut pts = Vec::with_capacity(7 * STEPS_PER_ARC + 1);

    let (mut rx, mut ry, mut rw, mut rh) = (x, y, w, h);
    for step in 0..7 {
        let dir = step % 4;
        // 统一先在标准 (0,0)-(1,1) 矩形算好，再按 flip_x / flip_y 镜像到对应象限
        let (sq_w, sq_h) = if dir % 2 == 0 {
            (rw * PHI_INV, rh)
        } else {
            (rw, rh * PHI_INV)
        };
        let (cx, cy, a0, a1) = match dir {
            // 左块：圆心在左下角 (rx + sq_w, ry + sq_h)，从左底到右上
            0 => (
                rx + sq_w,
                ry + sq_h,
                std::f32::consts::PI,
                std::f32::consts::FRAC_PI_2 * 3.0,
            ),
            // 上块：圆心在左下角 (rx, ry + sq_h)，从左上到右下
            1 => (
                rx,
                ry + sq_h,
                std::f32::consts::FRAC_PI_2 * 3.0,
                std::f32::consts::TAU,
            ),
            // 右块：圆心在左上角 (rx + (rw - sq_w), ry)，从右上到左下
            2 => (
                rx + rw - sq_w,
                ry,
                0.0,
                std::f32::consts::FRAC_PI_2,
            ),
            // 下块：圆心在右上角 (rx + rw, ry + (rh - sq_h))，从右下到左上
            _ => (
                rx + rw,
                ry + rh - sq_h,
                std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
            ),
        };
        let start_i = if step == 0 { 0 } else { 1 };
        for i in start_i..=STEPS_PER_ARC {
            let t = i as f32 / STEPS_PER_ARC as f32;
            let ang = a0 + (a1 - a0) * t;
            let mut px = cx + sq_w * ang.cos();
            let mut py = cy + sq_h * ang.sin();
            if flip_x {
                px = x + (x + w - px);
            }
            if flip_y {
                py = y + (y + h - py);
            }
            pts.push((px, py));
        }

        match dir {
            0 => {
                rx += sq_w;
                rw -= sq_w;
            }
            1 => {
                ry += sq_h;
                rh -= sq_h;
            }
            2 => {
                rw -= sq_w;
            }
            _ => {
                rh -= sq_h;
            }
        }
    }
    pts
}

/// 旋转/拉直过程中的细密 12×12 对齐网格线段。
pub fn fine_rotation_grid_segments(rect: (f32, f32, f32, f32)) -> Vec<((f32, f32), (f32, f32))> {
    let (x, y, w, h) = rect;
    if w <= 4.0 || h <= 4.0 {
        return Vec::new();
    }
    let mut segs = Vec::with_capacity(22);
    for i in 1..12 {
        let t = i as f32 / 12.0;
        segs.push(((x + w * t, y), (x + w * t, y + h)));
        segs.push(((x, y + h * t), (x + w, y + h * t)));
    }
    segs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_guide_mode_and_visibility_cycle() {
        let mut g = CropGuideMode::RuleOfThirds;
        for _ in 0..CropGuideMode::ALL.len() {
            g = g.next();
        }
        assert_eq!(g, CropGuideMode::RuleOfThirds);
        assert!(CropGuideMode::Triangle.supports_orientation());
        assert!(CropGuideMode::GoldenSpiral.supports_orientation());
        assert!(!CropGuideMode::RuleOfThirds.supports_orientation());

        let v = CropOverlayVisibility::Always;
        assert_eq!(v.next(), CropOverlayVisibility::Auto);
        assert_eq!(v.next().next(), CropOverlayVisibility::Never);
        assert_eq!(v.next().next().next(), CropOverlayVisibility::Always);
    }

    #[test]
    fn test_aspect_ratio_preset_matching_handles_flipped_orientations() {
        let orig = CropParams::default();
        assert_eq!(
            AspectRatioPreset::match_crop(&orig, 6000, 4000),
            AspectRatioPreset::Original
        );

        let free = CropParams {
            aspect_locked: false,
            ..Default::default()
        };
        assert_eq!(
            AspectRatioPreset::match_crop(&free, 6000, 4000),
            AspectRatioPreset::Free
        );

        // 4:5 竖幅在横图上互换为 5:4 仍应匹配 R4x5
        let portrait_4_5 = CropParams {
            aspect_locked: true,
            aspect_ratio: Some(0.8),
            ..Default::default()
        };
        assert_eq!(
            AspectRatioPreset::match_crop(&portrait_4_5, 6000, 4000),
            AspectRatioPreset::R4x5
        );
        let land_5_4 = CropParams {
            aspect_locked: true,
            aspect_ratio: Some(1.25),
            ..Default::default()
        };
        assert_eq!(
            AspectRatioPreset::match_crop(&land_5_4, 6000, 4000),
            AspectRatioPreset::R4x5
        );
    }

    #[test]
    fn test_hit_test_crop_overlay_corners_edges_inside_outside() {
        let rect = (100.0, 100.0, 200.0, 150.0);
        assert_eq!(
            hit_test_crop_overlay((102.0, 102.0), rect),
            CropHit::Handle(CropHandle::TopLeft)
        );
        assert_eq!(
            hit_test_crop_overlay((300.0, 250.0), rect),
            CropHit::Handle(CropHandle::BottomRight)
        );
        assert_eq!(
            hit_test_crop_overlay((200.0, 101.0), rect),
            CropHit::Handle(CropHandle::Top)
        );
        assert_eq!(
            hit_test_crop_overlay((101.0, 175.0), rect),
            CropHit::Handle(CropHandle::Left)
        );
        assert_eq!(hit_test_crop_overlay((200.0, 175.0), rect), CropHit::Inside);
        assert_eq!(
            hit_test_crop_overlay((50.0, 50.0), rect),
            CropHit::OutsideRotate
        );
    }

    #[test]
    fn test_guide_generators_cover_all_modes() {
        let rect = (10.0, 20.0, 300.0, 200.0);
        assert_eq!(guide_line_segments(rect, CropGuideMode::RuleOfThirds, 0).len(), 4);
        assert_eq!(guide_line_segments(rect, CropGuideMode::Grid, 0).len(), 10);
        assert_eq!(guide_line_segments(rect, CropGuideMode::Diagonal, 0).len(), 2);
        assert_eq!(guide_line_segments(rect, CropGuideMode::Triangle, 0).len(), 3);
        assert_eq!(guide_line_segments(rect, CropGuideMode::GoldenRatio, 0).len(), 4);
        assert_eq!(guide_line_segments(rect, CropGuideMode::GoldenSpiral, 0).len(), 7);
        assert!(!guide_line_segments(rect, CropGuideMode::AspectRatios, 0).is_empty());
        assert!(guide_line_segments(rect, CropGuideMode::Off, 0).is_empty());
        assert_eq!(fine_rotation_grid_segments(rect).len(), 22);

        let spiral = golden_spiral_polyline(rect, 0);
        assert!(spiral.len() > 100);
        for &(px, py) in &spiral {
            assert!(px >= rect.0 - 0.5 && px <= rect.0 + rect.2 + 0.5);
            assert!(py >= rect.1 - 0.5 && py <= rect.1 + rect.3 + 0.5);
        }
    }

    #[test]
    fn test_crop_stage_layout_keeps_base_scale_stable_under_small_rotation() {
        let c0 = CropParams::default();
        let c8 = CropParams {
            angle: 8.0,
            ..Default::default()
        };
        let l0 = CropStageLayout::compute((1000.0, 700.0), (6000, 4000), &c0);
        let l8 = CropStageLayout::compute((1000.0, 700.0), (6000, 4000), &c8);
        assert!(
            (l0.stage_scale - l8.stage_scale).abs() < 1e-6,
            "小角度旋转期间缩放不应跳动"
        );
    }
}
