//! 非破坏性裁切与拉直（对标 Lightroom Crop & Straighten）的纯几何与像素引擎。
//!
//! 职责边界：
//! - 全同步、零 UI 依赖；
//! - 坐标与解析无黑边约束（`constrain_crop_to_image` / `drag_crop_handle` / `move_crop_box` /
//!   `rotate_crop_preserving_frame` / `angle_from_straighten_line` / `project_*` / `unproject_*`）；
//! - 高精度像素重采样（`apply_crop8` / `apply_crop16`，支持双线性即时预览与双三次导出，
//!   `angle == 0` 走无损离散朝向 + `crop_imm` 快路径）；
//! - 旋转编辑态 BGRA 画布渲染（`render_rotated_canvas_bgra`），供 GPUI `RenderImage` 实时直出。
//!
//! 坐标系约定（与 [`photo_domain::CropParams`] 严格一致）：
//! 1. 先应用离散朝向（`quarter_turns` → `flip_h` → `flip_v`），得到尺寸 `(W, H)` 的 Oriented Image；
//! 2. 在以图像中心为原点的屏幕像素坐标系 `[-W/2, W/2] × [-H/2, H/2]` 中，将图像顺时针旋转
//!    `θ = angle.to_radians()`：
//!    - 正向（图像 → 拉直屏）：`sx = ix * cos(θ) - iy * sin(θ)`，`sy = ix * sin(θ) + iy * cos(θ)`
//!    - 逆向（拉直屏 → 图像）：`ix = sx * cos(θ) + sy * sin(θ)`，`iy = -sx * sin(θ) + sy * cos(θ)`
//! 3. 裁切框在拉直屏空间为轴对齐矩形 `[sx1, sx2] × [sy1, sy2]`，四角均落入原图矩形内的充要条件是：
//!    `|icx| + hw * |cos θ| + hh * |sin θ| <= W/2` 且 `|icy| + hw * |sin θ| + hh * |cos θ| <= H/2`。

use image::{RgbImage, imageops};
use photo_domain::{BBox, CropParams};
use rayon::prelude::*;

use crate::adjustments::Rgb16Image;

/// 像素重采样质量档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResampleQuality {
    /// 双线性插值（实时预览、裁切缩略图、交互态）
    Bilinear,
    /// 双三次 Catmull-Rom 4×4 插值（1:1 审焦、最终导出、剪贴板烘焙）
    Bicubic,
}

/// 裁切框拖拽手柄（8 手柄 + 框内平移 + 框外旋转）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl CropHandle {
    pub const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    pub fn is_corner(self) -> bool {
        matches!(
            self,
            Self::TopLeft | Self::TopRight | Self::BottomRight | Self::BottomLeft
        )
    }

    /// 手柄相对于锚点的 X 方向符号（-1 左、0 中、+1 右）。
    pub fn sign_x(self) -> f64 {
        match self {
            Self::TopLeft | Self::Left | Self::BottomLeft => -1.0,
            Self::Top | Self::Bottom => 0.0,
            Self::TopRight | Self::Right | Self::BottomRight => 1.0,
        }
    }

    /// 手柄相对于锚点的 Y 方向符号（-1 上、0 中、+1 下）。
    pub fn sign_y(self) -> f64 {
        match self {
            Self::TopLeft | Self::Top | Self::TopRight => -1.0,
            Self::Left | Self::Right => 0.0,
            Self::BottomLeft | Self::Bottom | Self::BottomRight => 1.0,
        }
    }
}

/// 拉直坐标系内的框几何（以图像中心为原点，单位：定向后图像像素）。
#[derive(Debug, Clone, Copy)]
struct ScreenBox {
    ow: f64,
    oh: f64,
    cx: f64,
    cy: f64,
    hw: f64,
    hh: f64,
    cos_t: f64,
    sin_t: f64,
    abs_cos: f64,
    abs_sin: f64,
}

impl ScreenBox {
    fn from_crop(crop: &CropParams, src_w: u32, src_h: u32) -> Self {
        let s = crop.sanitized();
        let (ow_u, oh_u) = s.oriented_dimensions(src_w, src_h);
        let ow = ow_u as f64;
        let oh = oh_u as f64;
        let sx1 = (s.left as f64 - 0.5) * ow;
        let sx2 = (s.right as f64 - 0.5) * ow;
        let sy1 = (s.top as f64 - 0.5) * oh;
        let sy2 = (s.bottom as f64 - 0.5) * oh;
        let theta = (s.angle as f64).to_radians();
        let cos_t = theta.cos();
        let sin_t = theta.sin();
        Self {
            ow,
            oh,
            cx: (sx1 + sx2) * 0.5,
            cy: (sy1 + sy2) * 0.5,
            hw: ((sx2 - sx1) * 0.5).max(0.5),
            hh: ((sy2 - sy1) * 0.5).max(0.5),
            cos_t,
            sin_t,
            abs_cos: cos_t.abs(),
            abs_sin: sin_t.abs(),
        }
    }

    /// 中心旋回原图坐标 `(icx, icy)`。
    fn image_center(&self) -> (f64, f64) {
        (
            self.cx * self.cos_t + self.cy * self.sin_t,
            -self.cx * self.sin_t + self.cy * self.cos_t,
        )
    }

    /// 将原图空间中心 `(icx, icy)` 正向旋回拉直屏坐标 `(cx, cy)`。
    fn screen_center_from_image(&self, icx: f64, icy: f64) -> (f64, f64) {
        (
            icx * self.cos_t - icy * self.sin_t,
            icx * self.sin_t + icy * self.cos_t,
        )
    }

    /// 半宽高在原图坐标轴上的投影半包络 `(ex, ey)`。
    fn image_extents(&self) -> (f64, f64) {
        (
            self.hw * self.abs_cos + self.hh * self.abs_sin,
            self.hw * self.abs_sin + self.hh * self.abs_cos,
        )
    }

    /// 转为归一化 `CropParams`（保留原裁切的非矩形属性）。
    fn to_crop(&self, template: &CropParams) -> CropParams {
        let left = ((self.cx - self.hw) / self.ow + 0.5) as f32;
        let right = ((self.cx + self.hw) / self.ow + 0.5) as f32;
        let top = ((self.cy - self.hh) / self.oh + 0.5) as f32;
        let bottom = ((self.cy + self.hh) / self.oh + 0.5) as f32;
        CropParams {
            left,
            top,
            right,
            bottom,
            ..*template
        }
        .sanitized()
    }
}

/// 验证裁切框四个角是否全部严格落入原图有效像区内（允许 1e-3 像素级浮点余量）。
pub fn crop_corners_inside_image(crop: &CropParams, src_w: u32, src_h: u32) -> bool {
    let b = ScreenBox::from_crop(crop, src_w, src_h);
    let (icx, icy) = b.image_center();
    let (ex, ey) = b.image_extents();
    const EPS: f64 = 1e-2;
    icx.abs() + ex <= b.ow * 0.5 + EPS && icy.abs() + ey <= b.oh * 0.5 + EPS
}

/// 在图像坐标系下对 `ScreenBox` 施加严格无黑边约束：先等比内缩（保持框纵横比），再钳制中心。
fn constrain_screen_box(mut b: ScreenBox) -> ScreenBox {
    let (ex, ey) = b.image_extents();
    let half_w = b.ow * 0.5;
    let half_h = b.oh * 0.5;

    let mut k = 1.0_f64;
    if ex > half_w && ex > 1e-6 {
        k = k.min(half_w / ex);
    }
    if ey > half_h && ey > 1e-6 {
        k = k.min(half_h / ey);
    }
    if k < 1.0 {
        b.hw *= k;
        b.hh *= k;
    }

    let (ex2, ey2) = b.image_extents();
    let max_icx = (half_w - ex2).max(0.0);
    let max_icy = (half_h - ey2).max(0.0);
    let (icx, icy) = b.image_center();
    let clamped_icx = icx.clamp(-max_icx, max_icx);
    let clamped_icy = icy.clamp(-max_icy, max_icy);
    let (cx, cy) = b.screen_center_from_image(clamped_icx, clamped_icy);
    b.cx = cx;
    b.cy = cy;
    b
}

/// 严格无黑边约束（Constrain to Image）：
/// - 若裁切框尺寸过大（旋转后投影超出图像边界），保持宽高比等比内缩；
/// - 若裁切框位置越界，在原图空间将中心钳制进可行域，然后旋回拉直坐标。
pub fn constrain_crop_to_image(crop: &CropParams, src_w: u32, src_h: u32) -> CropParams {
    let s = crop.sanitized();
    let mut b = constrain_screen_box(ScreenBox::from_crop(&s, src_w, src_h));

    // 避免 sanitized() 的 MIN_SPAN 强制扩张后略越界：仅在安全范围内返回
    let out = b.to_crop(&s);
    if crop_corners_inside_image(&out, src_w, src_h) {
        out
    } else {
        // 极端小图/窄幅兜底再缩 0.5%
        b.hw *= 0.995;
        b.hh *= 0.995;
        b.to_crop(&s)
    }
}

/// 框内平移裁切框（屏幕像素增量 `dx_px`, `dy_px`），在图像坐标系内顺滑钳制边界。
pub fn move_crop_box(
    crop: &CropParams,
    dx_px: f64,
    dy_px: f64,
    src_w: u32,
    src_h: u32,
) -> CropParams {
    let s = crop.sanitized();
    let mut b = ScreenBox::from_crop(&s, src_w, src_h);
    b.cx += dx_px;
    b.cy += dy_px;

    let (ex, ey) = b.image_extents();
    let max_icx = (b.ow * 0.5 - ex).max(0.0);
    let max_icy = (b.oh * 0.5 - ey).max(0.0);
    let (icx, icy) = b.image_center();
    let clamped_icx = icx.clamp(-max_icx, max_icx);
    let clamped_icy = icy.clamp(-max_icy, max_icy);
    let (cx, cy) = b.screen_center_from_image(clamped_icx, clamped_icy);
    b.cx = cx;
    b.cy = cy;
    b.to_crop(&s)
}

/// 基于拖动起点的快照 `base_crop` 更新拉直角度并施加无黑边约束：
/// 往大角度旋转时自动缩小框体避开黑角；往回旋回 0° 时基于 `base_crop` 自然恢复原框大小。
pub fn rotate_crop_preserving_frame(
    base_crop: &CropParams,
    new_angle_deg: f32,
    src_w: u32,
    src_h: u32,
) -> CropParams {
    let mut next = base_crop.sanitized();
    next.angle = if new_angle_deg.is_finite() {
        let clamped = new_angle_deg.clamp(-45.0, 45.0);
        if clamped.abs() < 1e-4 { 0.0 } else { clamped }
    } else {
        0.0
    };
    constrain_crop_to_image(&next, src_w, src_h)
}

/// 沿 `(cx0, cy0, hw0, hh0) -> (cx1, cy1, hw1, hh1)` 射线求满足无黑边不等式的最大 `t ∈ [0, 1]`。
#[allow(clippy::too_many_arguments)]
fn max_valid_ray_t(
    ow: f64,
    oh: f64,
    cos_t: f64,
    sin_t: f64,
    cx0: f64,
    cy0: f64,
    hw0: f64,
    hh0: f64,
    cx1: f64,
    cy1: f64,
    hw1: f64,
    hh1: f64,
) -> f64 {
    let abs_cos = cos_t.abs();
    let abs_sin = sin_t.abs();
    let half_w = ow * 0.5;
    let half_h = oh * 0.5;

    let icx0 = cx0 * cos_t + cy0 * sin_t;
    let icy0 = -cx0 * sin_t + cy0 * cos_t;
    let ex0 = hw0 * abs_cos + hh0 * abs_sin;
    let ey0 = hw0 * abs_sin + hh0 * abs_cos;

    let dcx = cx1 - cx0;
    let dcy = cy1 - cy0;
    let dicx = dcx * cos_t + dcy * sin_t;
    let dicy = -dcx * sin_t + dcy * cos_t;
    let dhw = hw1 - hw0;
    let dhh = hh1 - hh0;
    let dex = dhw * abs_cos + dhh * abs_sin;
    let dey = dhw * abs_sin + dhh * abs_cos;

    let mut t_max = 1.0_f64;
    let checks = [
        (dicx + dex, half_w - (icx0 + ex0)),
        (-dicx + dex, half_w - (-icx0 + ex0)),
        (dicy + dey, half_h - (icy0 + ey0)),
        (-dicy + dey, half_h - (-icy0 + ey0)),
    ];
    for (a, b) in checks {
        if a > 1e-9 {
            let bound = if b <= 0.0 { 0.0 } else { b / a };
            t_max = t_max.min(bound);
        }
    }
    t_max.clamp(0.0, 1.0)
}

/// 8 手柄拖拽缩放裁切框（严格锚定对侧角/边或中心 `alt_center`，不产生滑框抖动）：
/// - `lock_aspect`：保持当前锁定比例（角拖拽跨过对角线时自动切换横/竖比例，还原 LR 手感）；
/// - `alt_center`：以起拖中心为锚点对称缩放；
/// - 解析求射线最大系数 `t`，保证四顶点始终位于旋转后的图像内。
#[allow(clippy::too_many_arguments)]
pub fn drag_crop_handle(
    start_crop: &CropParams,
    handle: CropHandle,
    dx_px: f64,
    dy_px: f64,
    src_w: u32,
    src_h: u32,
    lock_aspect: bool,
    alt_center: bool,
) -> CropParams {
    let base = constrain_crop_to_image(start_crop, src_w, src_h);
    let b0 = ScreenBox::from_crop(&base, src_w, src_h);
    let min_half = (0.005 * b0.ow.min(b0.oh)).max(2.0).min(b0.ow.min(b0.oh) * 0.45);

    let sx = handle.sign_x();
    let sy = handle.sign_y();

    // 若锁比例：确定目标宽高比（优先采用 preset，否则沿用起拖框自身比例）
    let base_ratio = if let Some(r) = base.aspect_ratio {
        r as f64
    } else {
        (b0.hw / b0.hh).max(1e-4)
    };

    let propose_free = |dx: f64, dy: f64| -> (f64, f64, f64, f64) {
        if alt_center {
            let hw = if sx != 0.0 {
                (b0.hw + sx * dx).max(min_half)
            } else {
                b0.hw
            };
            let hh = if sy != 0.0 {
                (b0.hh + sy * dy).max(min_half)
            } else {
                b0.hh
            };
            (b0.cx, b0.cy, hw, hh)
        } else {
            let mut l = b0.cx - b0.hw;
            let mut r = b0.cx + b0.hw;
            let mut t = b0.cy - b0.hh;
            let mut bot = b0.cy + b0.hh;
            if sx < 0.0 {
                l = (l + dx).min(r - min_half * 2.0);
            } else if sx > 0.0 {
                r = (r + dx).max(l + min_half * 2.0);
            }
            if sy < 0.0 {
                t = (t + dy).min(bot - min_half * 2.0);
            } else if sy > 0.0 {
                bot = (bot + dy).max(t + min_half * 2.0);
            }
            ((l + r) * 0.5, (t + bot) * 0.5, (r - l) * 0.5, (bot - t) * 0.5)
        }
    };

    let (mut target_ratio, mut out_aspect_ratio) = (base_ratio, base.aspect_ratio);

    let (cx1, cy1, hw1, hh1) = if !lock_aspect {
        propose_free(dx_px, dy_px)
    } else {
        // 锚点：Alt 时为原框中心，否则为对侧角（角手柄）或对侧边中点（边手柄）
        let (ax, ay) = if alt_center {
            (b0.cx, b0.cy)
        } else {
            (b0.cx - sx * b0.hw, b0.cy - sy * b0.hh)
        };
        let mult = if alt_center { 1.0 } else { 2.0 };

        if handle.is_corner() {
            // 当前拖拽角在屏空间中的目标坐标
            let raw_x = b0.cx + sx * b0.hw + dx_px;
            let raw_y = b0.cy + sy * b0.hh + dy_px;
            let raw_w = (sx * (raw_x - ax)).max(min_half * mult);
            let raw_h = (sy * (raw_y - ay)).max(min_half * mult);

            // LR 标志性手感：角拖越对角线时自动翻转横竖比例
            let cur_is_land = base_ratio > 1.02;
            let cur_is_port = base_ratio < 0.98;
            if (cur_is_land && raw_h > raw_w * 1.15 && raw_h > min_half * mult * 1.5)
                || (cur_is_port && raw_w > raw_h * 1.15 && raw_w > min_half * mult * 1.5)
            {
                target_ratio = 1.0 / base_ratio;
                let orig_r = (b0.ow / b0.oh).max(1e-4);
                out_aspect_ratio = if (target_ratio - orig_r).abs() < 1e-3 {
                    None
                } else {
                    Some(target_ratio as f32)
                };
            }

            // 按沿目标纵横比射线投影（取更符合鼠标位置的大小）
            let (min_hw, min_hh) = if target_ratio >= 1.0 {
                (min_half * target_ratio, min_half)
            } else {
                (min_half, min_half / target_ratio)
            };
            let hw_from_w = (raw_w / mult).max(min_hw);
            let hw_from_h = ((raw_h / mult) * target_ratio).max(min_hw);
            // 取鼠标主拉动方向 / 均值投影
            let hw = (hw_from_w.max(hw_from_h)).max(min_hw);
            let hh = (hw / target_ratio).max(min_hh);
            let cx = if alt_center { ax } else { ax + sx * hw };
            let cy = if alt_center { ay } else { ay + sy * hh };
            (cx, cy, hw, hh)
        } else if sx != 0.0 {
            // 左右边手柄（锁比例）：对侧边中点锚定，上下对称缩放
            let raw_w = (sx * (b0.cx + sx * b0.hw + dx_px - ax)).max(min_half * mult);
            let hw = (raw_w / mult).max(min_half);
            let hh = (hw / target_ratio).max(min_half / target_ratio);
            let cx = if alt_center { ax } else { ax + sx * hw };
            (cx, b0.cy, hw, hh)
        } else {
            // 上下边手柄（锁比例）：对侧边中点锚定，左右对称缩放
            let raw_h = (sy * (b0.cy + sy * b0.hh + dy_px - ay)).max(min_half * mult);
            let hh = (raw_h / mult).max(min_half);
            let hw = (hh * target_ratio).max(min_half * target_ratio);
            let cy = if alt_center { ay } else { ay + sy * hh };
            (b0.cx, cy, hw, hh)
        }
    };

    // 1. 先沿 (start -> proposed) 射线求最大合法系数 t
    let t = max_valid_ray_t(
        b0.ow, b0.oh, b0.cos_t, b0.sin_t, b0.cx, b0.cy, b0.hw, b0.hh, cx1, cy1, hw1, hh1,
    );
    let mut cx = b0.cx + t * (cx1 - b0.cx);
    let mut cy = b0.cy + t * (cy1 - b0.cy);
    let mut hw = b0.hw + t * (hw1 - b0.hw);
    let mut hh = b0.hh + t * (hh1 - b0.hh);

    // 2. 自由比例且角拖拽撞到单侧边时，允许另一轴继续沿旋转边界顺滑滑动
    if !lock_aspect && handle.is_corner() && t < 0.999 {
        let tx = max_valid_ray_t(
            b0.ow, b0.oh, b0.cos_t, b0.sin_t, cx, cy, hw, hh, cx1, cy, hw1, hh,
        );
        if tx > 1e-4 {
            cx += tx * (cx1 - cx);
            hw += tx * (hw1 - hw);
        }
        let ty = max_valid_ray_t(
            b0.ow, b0.oh, b0.cos_t, b0.sin_t, cx, cy, hw, hh, cx, cy1, hw, hh1,
        );
        if ty > 1e-4 {
            cy += ty * (cy1 - cy);
            hh += ty * (hh1 - hh);
        }
    }

    let mut out_box = b0;
    out_box.cx = cx;
    out_box.cy = cy;
    out_box.hw = hw;
    out_box.hh = hh;
    let mut out = out_box.to_crop(&base);
    out.aspect_ratio = out_aspect_ratio;
    constrain_crop_to_image(&out, src_w, src_h)
}

/// 顺时针/逆时针 90° 旋转（`delta_cw = +1` 顺时针 90°，`-1` 逆时针 90°），
/// 同步变换已裁区域坐标并反转 `aspect_ratio`，保证所框画面内容一致。
pub fn apply_quarter_turn(crop: &CropParams, delta_cw: i8) -> CropParams {
    let mut s = crop.sanitized();
    let step = delta_cw.rem_euclid(4) as u8;
    if step == 0 {
        return s;
    }
    for _ in 0..step {
        let (l, t, r, b) = (s.left, s.top, s.right, s.bottom);
        s.left = 1.0 - b;
        s.top = l;
        s.right = 1.0 - t;
        s.bottom = r;
        s.quarter_turns = (s.quarter_turns + 1) % 4;
        if let Some(ar) = s.aspect_ratio {
            s.aspect_ratio = Some(1.0 / ar);
        }
    }
    s.sanitized()
}

/// 水平镜像翻转（同步镜像裁切框并取反拉直角度，保持所框内容一致）。
pub fn apply_flip_h(crop: &CropParams) -> CropParams {
    let mut s = crop.sanitized();
    let (l, r) = (s.left, s.right);
    s.left = 1.0 - r;
    s.right = 1.0 - l;
    s.angle = if s.angle.abs() < 1e-4 { 0.0 } else { -s.angle };
    s.flip_h = !s.flip_h;
    s.sanitized()
}

/// 垂直镜像翻转（同步镜像裁切框并取反拉直角度，保持所框内容一致）。
pub fn apply_flip_v(crop: &CropParams) -> CropParams {
    let mut s = crop.sanitized();
    let (t, b) = (s.top, s.bottom);
    s.top = 1.0 - b;
    s.bottom = 1.0 - t;
    s.angle = if s.angle.abs() < 1e-4 { 0.0 } else { -s.angle };
    s.flip_v = !s.flip_v;
    s.sanitized()
}

/// 横竖方向翻转（LR `X` 键）：保持中心不变，互换框的宽高比例并按原图内切，自动约束无黑边。
pub fn flip_crop_orientation(crop: &CropParams, src_w: u32, src_h: u32) -> CropParams {
    let s = constrain_crop_to_image(crop, src_w, src_h);
    let b = ScreenBox::from_crop(&s, src_w, src_h);
    let cur_w = b.hw * 2.0;
    let cur_h = b.hh * 2.0;
    let cur_r = (cur_w / cur_h).max(1e-4);
    let new_r = 1.0 / cur_r;
    // 保持近似面积（sqrt(cur_w * cur_h) 基准）重算宽高
    let area = cur_w * cur_h;
    let new_w = (area * new_r).sqrt();
    let new_h = (area / new_r).sqrt();

    let mut next_box = b;
    next_box.hw = new_w * 0.5;
    next_box.hh = new_h * 0.5;
    // 在调用 to_crop(&s) 前先按原图边界等比内缩，避免 0° 时 sanitized() 分别钳位宽高毁掉比例
    let mut out = constrain_screen_box(next_box).to_crop(&s);
    if let Some(ar) = out.aspect_ratio {
        out.aspect_ratio = Some(1.0 / ar);
    } else if s.aspect_locked {
        let orig_r = (b.ow / b.oh).max(1e-4);
        out.aspect_ratio = if (new_r - orig_r).abs() < 1e-3 {
            None
        } else {
            Some(new_r as f32)
        };
    }
    constrain_crop_to_image(&out, src_w, src_h)
}

/// 套用目标宽高比预设（`target_ratio = None` 且 `locked = true` 表示原图比例；
/// `locked = false` 表示切到自由裁切）。以当前裁切框为中心尽量保留原面积内切。
pub fn set_crop_aspect(
    crop: &CropParams,
    target_ratio: Option<f32>,
    locked: bool,
    src_w: u32,
    src_h: u32,
) -> CropParams {
    let mut s = constrain_crop_to_image(crop, src_w, src_h);
    s.aspect_locked = locked;
    s.aspect_ratio = target_ratio.filter(|r| r.is_finite() && *r > 0.01 && *r < 100.0);

    if !locked {
        return s;
    }

    let b = ScreenBox::from_crop(&s, src_w, src_h);
    let orig_r = (b.ow / b.oh).max(1e-4);
    let r = s.aspect_ratio.map(|v| v as f64).unwrap_or(orig_r);

    // 内切于当前框的 [2*hw, 2*hh] 内，尽量贴合当前范围
    let cur_r = (b.hw / b.hh).max(1e-4);
    let (new_hw, new_hh) = if r > cur_r {
        // 更宽：优先保留当前宽度，压缩高度（若超出当前框高则以框高为准，或等比居中）
        (b.hw, b.hw / r)
    } else {
        (b.hh * r, b.hh)
    };
    let mut next = b;
    next.hw = new_hw;
    next.hh = new_hh;
    let out = constrain_screen_box(next).to_crop(&s);
    constrain_crop_to_image(&out, src_w, src_h)
}

/// 由拉直参考线两点 `p1 -> p2`（屏幕坐标，+X 向右、+Y 向下）计算新的图像旋转角（度）。
///
/// 直线偏离最近水平或垂直轴的角度会以反向施加到 `current_angle` 上：
/// 例如水平地平线向右下方倾斜 +3°（`dy > 0, dx > 0`），则图像应逆时针转 -3° 把地平线放平。
/// 两点距离过近（< 8px）返回 `None`。
pub fn angle_from_straighten_line(
    p1: (f64, f64),
    p2: (f64, f64),
    current_angle_deg: f32,
) -> Option<f32> {
    let dx = p2.0 - p1.0;
    let dy = p2.1 - p1.1;
    if dx.hypot(dy) < 8.0 {
        return None;
    }
    let raw_deg = dy.atan2(dx).to_degrees();
    // 归一化到 [-45, 45]，找离最近 90° 倍数（水平或垂直基准线）的偏差角
    let snapped = (raw_deg / 90.0).round() * 90.0;
    let tilt = raw_deg - snapped;
    let next = (current_angle_deg as f64 - tilt).clamp(-45.0, 45.0) as f32;
    Some(if next.abs() < 1e-4 { 0.0 } else { next })
}

/// 原图归一化点 `(u, v) ∈ [0, 1]²` 映射到裁切后画面的归一化坐标 `(cu, cv)`。
pub fn project_point_orig_to_cropped(
    u: f32,
    v: f32,
    crop: &CropParams,
    src_w: u32,
    src_h: u32,
) -> (f32, f32) {
    let s = crop.sanitized();
    if s.is_identity() {
        return (u, v);
    }
    let (mut ou, mut ov) = match s.quarter_turns % 4 {
        0 => (u as f64, v as f64),
        1 => (1.0 - v as f64, u as f64),
        2 => (1.0 - u as f64, 1.0 - v as f64),
        _ => (v as f64, 1.0 - u as f64),
    };
    if s.flip_h {
        ou = 1.0 - ou;
    }
    if s.flip_v {
        ov = 1.0 - ov;
    }
    let b = ScreenBox::from_crop(&s, src_w, src_h);
    let ix = (ou - 0.5) * b.ow;
    let iy = (ov - 0.5) * b.oh;
    let sx = ix * b.cos_t - iy * b.sin_t;
    let sy = ix * b.sin_t + iy * b.cos_t;
    let sx1 = b.cx - b.hw;
    let sy1 = b.cy - b.hh;
    let cu = (sx - sx1) / (b.hw * 2.0);
    let cv = (sy - sy1) / (b.hh * 2.0);
    (cu as f32, cv as f32)
}

/// 原图归一化检测框映射到裁切后画面的外接矩形；若完全落在裁切区域之外则返回 `None`。
pub fn project_bbox_orig_to_cropped(
    bbox: &BBox,
    crop: &CropParams,
    src_w: u32,
    src_h: u32,
) -> Option<BBox> {
    if crop.is_identity() {
        return Some(*bbox);
    }
    let corners = [
        (bbox.x1, bbox.y1),
        (bbox.x2, bbox.y1),
        (bbox.x2, bbox.y2),
        (bbox.x1, bbox.y2),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (u, v) in corners {
        let (cx, cy) = project_point_orig_to_cropped(u, v, crop, src_w, src_h);
        min_x = min_x.min(cx);
        min_y = min_y.min(cy);
        max_x = max_x.max(cx);
        max_y = max_y.max(cy);
    }
    let x1 = min_x.clamp(0.0, 1.0);
    let y1 = min_y.clamp(0.0, 1.0);
    let x2 = max_x.clamp(0.0, 1.0);
    let y2 = max_y.clamp(0.0, 1.0);
    if (x2 - x1) * (y2 - y1) < 1e-4 {
        None
    } else {
        Some(BBox { x1, y1, x2, y2 })
    }
}

/// 裁切后画面归一化坐标 `(cu, cv)` 逆映射回原图归一化坐标 `(u, v)`（落在原图外返回 `None`）。
pub fn unproject_point_cropped_to_orig(
    cu: f32,
    cv: f32,
    crop: &CropParams,
    src_w: u32,
    src_h: u32,
) -> Option<(f32, f32)> {
    let s = crop.sanitized();
    if s.is_identity() {
        if (0.0..=1.0).contains(&cu) && (0.0..=1.0).contains(&cv) {
            return Some((cu, cv));
        }
        return None;
    }
    let b = ScreenBox::from_crop(&s, src_w, src_h);
    let sx = (b.cx - b.hw) + cu as f64 * (b.hw * 2.0);
    let sy = (b.cy - b.hh) + cv as f64 * (b.hh * 2.0);
    let ix = sx * b.cos_t + sy * b.sin_t;
    let iy = -sx * b.sin_t + sy * b.cos_t;
    let mut ou = ix / b.ow + 0.5;
    let mut ov = iy / b.oh + 0.5;
    if !(-1e-3..=1.001).contains(&ou) || !(-1e-3..=1.001).contains(&ov) {
        return None;
    }
    ou = ou.clamp(0.0, 1.0);
    ov = ov.clamp(0.0, 1.0);
    if s.flip_v {
        ov = 1.0 - ov;
    }
    if s.flip_h {
        ou = 1.0 - ou;
    }
    let (u, v) = match s.quarter_turns % 4 {
        0 => (ou, ov),
        1 => (ov, 1.0 - ou),
        2 => (1.0 - ou, 1.0 - ov),
        _ => (1.0 - ov, ou),
    };
    Some((u as f32, v as f32))
}

/// 离散朝向变换（8-bit）：先 `quarter_turns` 顺时针 90°，再 `flip_h`，再 `flip_v`。
pub fn apply_orientation8(
    img: &RgbImage,
    quarter_turns: u8,
    flip_h: bool,
    flip_v: bool,
) -> RgbImage {
    let mut out = match quarter_turns % 4 {
        0 => img.clone(),
        1 => imageops::rotate90(img),
        2 => imageops::rotate180(img),
        _ => imageops::rotate270(img),
    };
    if flip_h {
        imageops::flip_horizontal_in_place(&mut out);
    }
    if flip_v {
        imageops::flip_vertical_in_place(&mut out);
    }
    out
}

/// 离散朝向变换（16-bit）：先 `quarter_turns` 顺时针 90°，再 `flip_h`，再 `flip_v`。
pub fn apply_orientation16(
    img: &Rgb16Image,
    quarter_turns: u8,
    flip_h: bool,
    flip_v: bool,
) -> Rgb16Image {
    let mut out = match quarter_turns % 4 {
        0 => img.clone(),
        1 => imageops::rotate90(img),
        2 => imageops::rotate180(img),
        _ => imageops::rotate270(img),
    };
    if flip_h {
        imageops::flip_horizontal_in_place(&mut out);
    }
    if flip_v {
        imageops::flip_vertical_in_place(&mut out);
    }
    out
}

/// 8-bit 非破坏裁切与拉直重采样。
pub fn apply_crop8(img: &RgbImage, crop: &CropParams, quality: ResampleQuality) -> RgbImage {
    let s = crop.sanitized();
    if s.is_identity() {
        return img.clone();
    }
    let oriented = apply_orientation8(img, s.quarter_turns, s.flip_h, s.flip_v);
    let (ow, oh) = oriented.dimensions();
    if ow == 0 || oh == 0 {
        return oriented;
    }
    if s.angle.abs() < 1e-4 {
        let (x1, y1, cw, ch) = axis_aligned_crop_rect(&s, ow, oh);
        return imageops::crop_imm(&oriented, x1, y1, cw, ch).to_image();
    }

    let constrained = constrain_crop_to_image(&s, img.width(), img.height());
    let (out_w, out_h) = constrained.output_dimensions(img.width(), img.height());
    let b = ScreenBox::from_crop(&constrained, img.width(), img.height());
    let sx1 = b.cx - b.hw;
    let sy1 = b.cy - b.hh;
    let span_w = b.hw * 2.0;
    let span_h = b.hh * 2.0;
    let ow_f = ow as f64;
    let oh_f = oh as f64;

    let src_raw = oriented.as_raw();
    let stride = ow as usize * 3;
    let mut dst_raw = vec![0u8; out_w as usize * out_h as usize * 3];

    dst_raw
        .par_chunks_mut(out_w as usize * 3)
        .enumerate()
        .for_each(|(oy, row)| {
            let v = (oy as f64 + 0.5) / out_h as f64;
            let sy = sy1 + v * span_h;
            for ox in 0..out_w as usize {
                let u = (ox as f64 + 0.5) / out_w as f64;
                let sx = sx1 + u * span_w;
                let ix = sx * b.cos_t + sy * b.sin_t;
                let iy = -sx * b.sin_t + sy * b.cos_t;
                let fx = ix + ow_f * 0.5 - 0.5;
                let fy = iy + oh_f * 0.5 - 0.5;
                let rgb = match quality {
                    ResampleQuality::Bilinear => sample_bilinear_u8(src_raw, ow, oh, stride, fx, fy),
                    ResampleQuality::Bicubic => sample_bicubic_u8(src_raw, ow, oh, stride, fx, fy),
                };
                let dst = &mut row[ox * 3..ox * 3 + 3];
                dst.copy_from_slice(&rgb);
            }
        });

    RgbImage::from_raw(out_w, out_h, dst_raw).expect("dst_raw size matches out_w*out_h*3")
}

/// 16-bit 非破坏裁切与拉直重采样（保留 RAW 16-bit 精度供后续色调调整）。
pub fn apply_crop16(img: &Rgb16Image, crop: &CropParams, quality: ResampleQuality) -> Rgb16Image {
    let s = crop.sanitized();
    if s.is_identity() {
        return img.clone();
    }
    let oriented = apply_orientation16(img, s.quarter_turns, s.flip_h, s.flip_v);
    let (ow, oh) = oriented.dimensions();
    if ow == 0 || oh == 0 {
        return oriented;
    }
    if s.angle.abs() < 1e-4 {
        let (x1, y1, cw, ch) = axis_aligned_crop_rect(&s, ow, oh);
        return imageops::crop_imm(&oriented, x1, y1, cw, ch).to_image();
    }

    let constrained = constrain_crop_to_image(&s, img.width(), img.height());
    let (out_w, out_h) = constrained.output_dimensions(img.width(), img.height());
    let b = ScreenBox::from_crop(&constrained, img.width(), img.height());
    let sx1 = b.cx - b.hw;
    let sy1 = b.cy - b.hh;
    let span_w = b.hw * 2.0;
    let span_h = b.hh * 2.0;
    let ow_f = ow as f64;
    let oh_f = oh as f64;

    let src_raw = oriented.as_raw();
    let stride = ow as usize * 3;
    let mut dst_raw = vec![0u16; out_w as usize * out_h as usize * 3];

    dst_raw
        .par_chunks_mut(out_w as usize * 3)
        .enumerate()
        .for_each(|(oy, row)| {
            let v = (oy as f64 + 0.5) / out_h as f64;
            let sy = sy1 + v * span_h;
            for ox in 0..out_w as usize {
                let u = (ox as f64 + 0.5) / out_w as f64;
                let sx = sx1 + u * span_w;
                let ix = sx * b.cos_t + sy * b.sin_t;
                let iy = -sx * b.sin_t + sy * b.cos_t;
                let fx = ix + ow_f * 0.5 - 0.5;
                let fy = iy + oh_f * 0.5 - 0.5;
                let rgb = match quality {
                    ResampleQuality::Bilinear => {
                        sample_bilinear_u16(src_raw, ow, oh, stride, fx, fy)
                    }
                    ResampleQuality::Bicubic => {
                        sample_bicubic_u16(src_raw, ow, oh, stride, fx, fy)
                    }
                };
                let dst = &mut row[ox * 3..ox * 3 + 3];
                dst.copy_from_slice(&rgb);
            }
        });

    Rgb16Image::from_raw(out_w, out_h, dst_raw).expect("dst_raw size matches out_w*out_h*3")
}

/// 生成「裁切编辑态」完整外接旋转画布的 **BGRA** 字节（GPUI `RenderImage` 原生通道序），
/// 原图外区域 `alpha = 0`（透明），边缘带 1px 抗锯齿过渡，零 JPEG 编解码开销。
pub fn render_rotated_canvas_bgra(
    img: &RgbImage,
    quarter_turns: u8,
    flip_h: bool,
    flip_v: bool,
    angle_deg: f32,
    max_edge: u32,
) -> (u32, u32, Vec<u8>) {
    let oriented = apply_orientation8(img, quarter_turns, flip_h, flip_v);
    let (ow, oh) = oriented.dimensions();
    if ow == 0 || oh == 0 {
        return (1, 1, vec![0, 0, 0, 0]);
    }
    let angle = if angle_deg.is_finite() {
        angle_deg.clamp(-45.0, 45.0)
    } else {
        0.0
    };
    let theta = (angle as f64).to_radians();
    let cos_t = theta.cos();
    let sin_t = theta.sin();
    let ow_f = ow as f64;
    let oh_f = oh as f64;
    let bw = ow_f * cos_t.abs() + oh_f * sin_t.abs();
    let bh = ow_f * sin_t.abs() + oh_f * cos_t.abs();
    let scale = if max_edge > 0 && bw.max(bh) > max_edge as f64 {
        max_edge as f64 / bw.max(bh)
    } else {
        1.0
    };
    let canvas_w = (bw * scale).round().max(1.0) as u32;
    let canvas_h = (bh * scale).round().max(1.0) as u32;

    let src_raw = oriented.as_raw();
    let stride = ow as usize * 3;
    let mut bgra = vec![0u8; canvas_w as usize * canvas_h as usize * 4];
    let half_cw = canvas_w as f64 * 0.5;
    let half_ch = canvas_h as f64 * 0.5;
    let half_ow = ow_f * 0.5;
    let half_oh = oh_f * 0.5;

    bgra.par_chunks_mut(canvas_w as usize * 4)
        .enumerate()
        .for_each(|(oy, row)| {
            let sy = (oy as f64 + 0.5 - half_ch) / scale;
            for ox in 0..canvas_w as usize {
                let sx = (ox as f64 + 0.5 - half_cw) / scale;
                let ix = sx * cos_t + sy * sin_t;
                let iy = -sx * sin_t + sy * cos_t;
                let dx = half_ow - ix.abs();
                let dy = half_oh - iy.abs();
                if dx <= -0.5 || dy <= -0.5 {
                    continue;
                }
                let ax = (dx + 0.5).clamp(0.0, 1.0);
                let ay = (dy + 0.5).clamp(0.0, 1.0);
                let alpha = (ax * ay * 255.0).round() as u8;
                let fx = ix + half_ow - 0.5;
                let fy = iy + half_oh - 0.5;
                let [r, g, b] = sample_bilinear_u8(src_raw, ow, oh, stride, fx, fy);
                let px = &mut row[ox * 4..ox * 4 + 4];
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = alpha;
            }
        });

    (canvas_w, canvas_h, bgra)
}

fn axis_aligned_crop_rect(s: &CropParams, ow: u32, oh: u32) -> (u32, u32, u32, u32) {
    let x1 = ((s.left as f64 * ow as f64).round() as u32).min(ow.saturating_sub(1));
    let y1 = ((s.top as f64 * oh as f64).round() as u32).min(oh.saturating_sub(1));
    let cw = (((s.right - s.left) as f64 * ow as f64).round().max(1.0) as u32).min(ow - x1);
    let ch = (((s.bottom - s.top) as f64 * oh as f64).round().max(1.0) as u32).min(oh - y1);
    (x1, y1, cw.max(1), ch.max(1))
}

#[inline]
fn sample_bilinear_u8(src: &[u8], w: u32, h: u32, stride: usize, fx: f64, fy: f64) -> [u8; 3] {
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;
    let fx = fx.clamp(0.0, max_x as f64);
    let fy = fy.clamp(0.0, max_y as f64);
    let x0 = (fx.floor() as isize).clamp(0, max_x);
    let y0 = (fy.floor() as isize).clamp(0, max_y);
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let i00 = y0 as usize * stride + x0 as usize * 3;
    let i10 = y0 as usize * stride + x1 as usize * 3;
    let i01 = y1 as usize * stride + x0 as usize * 3;
    let i11 = y1 as usize * stride + x1 as usize * 3;

    let mut out = [0u8; 3];
    for c in 0..3 {
        let v = src[i00 + c] as f64 * w00
            + src[i10 + c] as f64 * w10
            + src[i01 + c] as f64 * w01
            + src[i11 + c] as f64 * w11;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    out
}

#[inline]
fn sample_bilinear_u16(src: &[u16], w: u32, h: u32, stride: usize, fx: f64, fy: f64) -> [u16; 3] {
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;
    let fx = fx.clamp(0.0, max_x as f64);
    let fy = fy.clamp(0.0, max_y as f64);
    let x0 = (fx.floor() as isize).clamp(0, max_x);
    let y0 = (fy.floor() as isize).clamp(0, max_y);
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let i00 = y0 as usize * stride + x0 as usize * 3;
    let i10 = y0 as usize * stride + x1 as usize * 3;
    let i01 = y1 as usize * stride + x0 as usize * 3;
    let i11 = y1 as usize * stride + x1 as usize * 3;

    let mut out = [0u16; 3];
    for c in 0..3 {
        let v = src[i00 + c] as f64 * w00
            + src[i10 + c] as f64 * w10
            + src[i01 + c] as f64 * w01
            + src[i11 + c] as f64 * w11;
        out[c] = v.round().clamp(0.0, 65535.0) as u16;
    }
    out
}

#[inline]
fn catmull_rom_weights(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

#[inline]
fn sample_bicubic_u8(src: &[u8], w: u32, h: u32, stride: usize, fx: f64, fy: f64) -> [u8; 3] {
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;
    let fx = fx.clamp(0.0, max_x as f64);
    let fy = fy.clamp(0.0, max_y as f64);
    let ix = fx.floor() as isize;
    let iy = fy.floor() as isize;
    let wx = catmull_rom_weights(fx - ix as f64);
    let wy = catmull_rom_weights(fy - iy as f64);

    let mut acc = [0.0_f64; 3];
    for (ky, &wy_k) in (-1isize..=2).zip(&wy) {
        let sy = (iy + ky).clamp(0, max_y) as usize * stride;
        for (kx, &wx_k) in (-1isize..=2).zip(&wx) {
            let sx = (ix + kx).clamp(0, max_x) as usize * 3;
            let weight = wx_k * wy_k;
            let idx = sy + sx;
            acc[0] += src[idx] as f64 * weight;
            acc[1] += src[idx + 1] as f64 * weight;
            acc[2] += src[idx + 2] as f64 * weight;
        }
    }
    [
        acc[0].round().clamp(0.0, 255.0) as u8,
        acc[1].round().clamp(0.0, 255.0) as u8,
        acc[2].round().clamp(0.0, 255.0) as u8,
    ]
}

#[inline]
fn sample_bicubic_u16(src: &[u16], w: u32, h: u32, stride: usize, fx: f64, fy: f64) -> [u16; 3] {
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;
    let fx = fx.clamp(0.0, max_x as f64);
    let fy = fy.clamp(0.0, max_y as f64);
    let ix = fx.floor() as isize;
    let iy = fy.floor() as isize;
    let wx = catmull_rom_weights(fx - ix as f64);
    let wy = catmull_rom_weights(fy - iy as f64);

    let mut acc = [0.0_f64; 3];
    for (ky, &wy_k) in (-1isize..=2).zip(&wy) {
        let sy = (iy + ky).clamp(0, max_y) as usize * stride;
        for (kx, &wx_k) in (-1isize..=2).zip(&wx) {
            let sx = (ix + kx).clamp(0, max_x) as usize * 3;
            let weight = wx_k * wy_k;
            let idx = sy + sx;
            acc[0] += src[idx] as f64 * weight;
            acc[1] += src[idx + 1] as f64 * weight;
            acc[2] += src[idx + 2] as f64 * weight;
        }
    }
    [
        acc[0].round().clamp(0.0, 65535.0) as u16,
        acc[1].round().clamp(0.0, 65535.0) as u16,
        acc[2].round().clamp(0.0, 65535.0) as u16,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constrain_crop_across_all_angles_guarantees_no_black_border() {
        let base = CropParams::default();
        for deg in (-45..=45).step_by(3) {
            let rotated = rotate_crop_preserving_frame(&base, deg as f32, 600, 400);
            assert!(
                crop_corners_inside_image(&rotated, 600, 400),
                "deg={deg} 越界: {rotated:?}"
            );
            if deg != 0 {
                assert!(rotated.right - rotated.left < 1.0);
                assert!(rotated.bottom - rotated.top < 1.0);
            }
        }
        // 往回旋回 0° 时自动还原全图
        let back = rotate_crop_preserving_frame(&base, 0.0, 600, 400);
        assert!(back.is_identity());
    }

    #[test]
    fn test_move_and_drag_crop_stay_within_rotated_image() {
        let rotated = rotate_crop_preserving_frame(&CropParams::default(), 15.0, 600, 400);
        let moved = move_crop_box(&rotated, 5000.0, -5000.0, 600, 400);
        assert!(crop_corners_inside_image(&moved, 600, 400));

        // 8 个手柄大幅外拖 + Alt 中心缩放 + 自由比例均不越界
        for handle in CropHandle::ALL {
            for &lock in &[true, false] {
                for &alt in &[false, true] {
                    let dragged = drag_crop_handle(
                        &rotated,
                        handle,
                        handle.sign_x() * 800.0,
                        handle.sign_y() * 800.0,
                        600,
                        400,
                        lock,
                        alt,
                    );
                    assert!(
                        crop_corners_inside_image(&dragged, 600, 400),
                        "handle={handle:?} lock={lock} alt={alt} 越界: {dragged:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_corner_drag_flips_orientation_when_pulled_across_diagonal() {
        let base = CropParams {
            left: 0.2,
            top: 0.2,
            right: 0.8,
            bottom: 0.6,
            aspect_locked: true,
            aspect_ratio: Some(1.5),
            ..Default::default()
        };
        // 原框 360×160 (w>h)，把右下角往左下高窄拉 (raw_h >> raw_w)
        let flipped = drag_crop_handle(&base, CropHandle::BottomRight, -240.0, 120.0, 600, 400, true, false);
        let (ow, oh) = flipped.output_dimensions(600, 400);
        assert!(oh > ow, "角拖拽越过对角线应翻成竖构图: {ow}×{oh}");
        assert!(
            flipped
                .aspect_ratio
                .is_some_and(|r| (r - (1.0 / 1.5)).abs() < 1e-2)
        );
    }

    #[test]
    fn test_quarter_turns_and_flips_preserve_subject_region_and_ratio() {
        let c = CropParams {
            left: 0.1,
            top: 0.2,
            right: 0.5,
            bottom: 0.7,
            aspect_ratio: Some(0.8),
            ..Default::default()
        };
        let cw = apply_quarter_turn(&c, 1);
        assert_eq!(cw.quarter_turns, 1);
        assert!((cw.left - 0.3).abs() < 1e-5);
        assert!((cw.top - 0.1).abs() < 1e-5);
        assert!((cw.right - 0.8).abs() < 1e-5);
        assert!((cw.bottom - 0.5).abs() < 1e-5);
        assert!((cw.aspect_ratio.unwrap() - 1.25).abs() < 1e-4);

        let ccw = apply_quarter_turn(&cw, -1);
        assert_eq!(ccw.quarter_turns, 0);
        assert!((ccw.left - c.left).abs() < 1e-5);
        assert!((ccw.top - c.top).abs() < 1e-5);

        let fh = apply_flip_h(&CropParams {
            left: 0.1,
            right: 0.4,
            angle: 5.0,
            ..Default::default()
        });
        assert!(fh.flip_h);
        assert!((fh.left - 0.6).abs() < 1e-5);
        assert!((fh.right - 0.9).abs() < 1e-5);
        assert_eq!(fh.angle, -5.0);
    }

    #[test]
    fn test_straighten_line_and_point_roundtrip() {
        // 向右下倾斜 +4° 的水平线 → 图像应旋转 -4°
        let angle = angle_from_straighten_line((0.0, 0.0), (100.0, (4.0_f64).to_radians().tan() * 100.0), 0.0)
            .unwrap();
        assert!((angle - (-4.0)).abs() < 0.05, "got {angle}");

        // 点与框正逆映射在旋转+翻转+90°旋转组合下闭环
        let crop = CropParams {
            left: 0.2,
            top: 0.25,
            right: 0.75,
            bottom: 0.8,
            angle: 12.5,
            quarter_turns: 1,
            flip_h: true,
            flip_v: false,
            aspect_locked: false,
            aspect_ratio: None,
        };
        let (cu, cv) = project_point_orig_to_cropped(0.5, 0.5, &crop, 800, 600);
        let (u2, v2) = unproject_point_cropped_to_orig(cu, cv, &crop, 800, 600).unwrap();
        assert!((u2 - 0.5).abs() < 1e-4 && (v2 - 0.5).abs() < 1e-4);
    }

    #[test]
    fn test_apply_crop8_and_render_rotated_canvas_bgra_pixels() {
        // 制作四角不同纯色 + 无黑像素的原图
        let img = RgbImage::from_fn(200, 120, |x, y| {
            let r = if x < 100 { 220 } else { 80 };
            let g = if y < 60 { 200 } else { 90 };
            image::Rgb([r, g, 160])
        });

        // 1. 90° 顺时针旋转：原左上 (220,200,160) 应落到右上角
        let rot90 = apply_crop8(
            &img,
            &CropParams {
                quarter_turns: 1,
                ..Default::default()
            },
            ResampleQuality::Bilinear,
        );
        assert_eq!(rot90.dimensions(), (120, 200));
        assert_eq!(rot90.get_pixel(119, 0), &image::Rgb([220, 200, 160]));

        // 2. 带 18° 拉直裁剪（Bicubic）：四角不得出现黑像素
        let c = rotate_crop_preserving_frame(&CropParams::default(), 18.0, 200, 120);
        let cropped = apply_crop8(&img, &c, ResampleQuality::Bicubic);
        let (cw, ch) = cropped.dimensions();
        for &(x, y) in &[(0, 0), (cw - 1, 0), (0, ch - 1), (cw - 1, ch - 1)] {
            let p = cropped.get_pixel(x, y);
            assert!(p[0] >= 70 && p[1] >= 80 && p[2] >= 150, "黑角 ({x},{y}): {p:?}");
        }

        // 3. BGRA 旋转画布：通道顺序正确（[B, G, R, A]），角外透明 alpha=0，中心不透明 alpha=255
        let (bw, bh, bgra) = render_rotated_canvas_bgra(&img, 0, false, false, 20.0, 0);
        assert!(bw > 200 && bh > 120);
        // (0, 0) 外接框角落必为透明
        assert_eq!(&bgra[0..4], &[0, 0, 0, 0]);
        // 正中心像素不透明，且 B=160
        let mid_idx = ((bh / 2) as usize * bw as usize + (bw / 2) as usize) * 4;
        assert_eq!(bgra[mid_idx + 3], 255);
        assert!((bgra[mid_idx] as i32 - 160).abs() <= 5);
    }

    #[test]
    fn test_rotated_45_protruding_corner_preserves_box_size_without_clipping() {
        // 3:2 横图旋转 45° 时，右上/左下突出角区域在拉直坐标系中有 top < 0 或 bottom > 1
        let small = CropParams {
            left: 0.4,
            top: 0.4,
            right: 0.6,
            bottom: 0.6,
            angle: 45.0,
            ..Default::default()
        };
        let w0 = small.right - small.left;
        let h0 = small.bottom - small.top;
        let moved = move_crop_box(&small, 400.0, -400.0, 600, 400);
        assert!(crop_corners_inside_image(&moved, 600, 400));
        assert!(
            ((moved.right - moved.left) - w0).abs() < 1e-4
                && ((moved.bottom - moved.top) - h0).abs() < 1e-4,
            "移至旋转突出角时框尺寸不应被压扁: {moved:?}"
        );
    }
}
