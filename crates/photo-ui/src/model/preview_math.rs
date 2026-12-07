//! 预览缩放/平移纯数学函数（对应 §4.6）。

pub type Vec2 = (f64, f64);

/// 预览居中偏移：图片 <= 容器时居中（>=0），> 容器时为负
pub fn preview_center_offset(disp: f64, container: f64) -> f64 {
    (container - disp) / 2.0
}

/// 单轴平移钳制：图片 <= 容器时不允许平移；> 容器时边缘不可进入视口
pub fn clamp_pan_axis(disp: f64, container: f64, pan: f64) -> f64 {
    if disp <= container {
        return 0.0;
    }
    let center = preview_center_offset(disp, container);
    pan.clamp(container - disp - center, -center)
}

/// 光标中心缩放：保持光标下的图像点不动，返回新 pan
pub fn pan_after_cursor_zoom(
    old_disp: Vec2,
    new_disp: Vec2,
    container: Vec2,
    pan: Vec2,
    cursor: Vec2,
) -> Vec2 {
    let axis = |old_d: f64, new_d: f64, c: f64, p: f64, cur: f64| -> f64 {
        let old_origin = preview_center_offset(old_d, c) + p;
        let r = if old_d > 0.0 { new_d / old_d } else { 1.0 };
        let new_origin = cur - (cur - old_origin) * r;
        new_origin - preview_center_offset(new_d, c)
    };

    (
        axis(old_disp.0, new_disp.0, container.0, pan.0, cursor.0),
        axis(old_disp.1, new_disp.1, container.1, pan.1, cursor.1),
    )
}


/// 滚轮滚动：只有内容确实溢出视口才有得滚。
///
/// 返回新的 pan；`None` = 当前没有可滚动的方向（图片完整可见），调用方据此回退成缩放
/// ——滚轮不该是死的（用户报「单张视图下不能用鼠标滚轮滚动图片」）。
///
/// 约定：纵向滚轮滚纵向；按住 Shift 改滚横向（外接鼠标的常见约定），横向不溢出时
/// 仍回落到纵向；触控板的横向分量（delta.x）不需要修饰键。两个方向都按显示尺寸钳制。
pub fn wheel_scroll_pan(
    disp: Vec2,
    container: Vec2,
    pan: Vec2,
    delta: Vec2,
    shift: bool,
) -> Option<Vec2> {
    const OVERFLOW_EPS: f64 = 0.5;
    let over_x = disp.0 > container.0 + OVERFLOW_EPS;
    let over_y = disp.1 > container.1 + OVERFLOW_EPS;
    let mut next = pan;
    let mut moved = false;
    if shift && over_x && delta.1.abs() > 0.0 {
        next.0 = clamp_pan_axis(disp.0, container.0, next.0 - delta.1);
        moved = true;
    } else if over_y && delta.1.abs() > 0.0 {
        next.1 = clamp_pan_axis(disp.1, container.1, next.1 - delta.1);
        moved = true;
    }
    if over_x && delta.0.abs() > 0.0 {
        next.0 = clamp_pan_axis(disp.0, container.0, next.0 - delta.0);
        moved = true;
    }
    moved.then_some(next)
}

/// 预览视口内边距（px，四周各一份；渲染与「适应窗口」换算必须同源）
pub const PREVIEW_PAD: f64 = 16.0;

/// 「主体框居中」（Z）把检测框放大到视口的这个比例：留一圈上下文，
/// 不至于贴边到看不出主体在画面里的位置。
pub const SUBJECT_FILL: f64 = 0.7;

/// 缩放下限 / 上限（相对「适应窗口」的倍率）
pub const ZOOM_MIN: f64 = 0.1;
pub const ZOOM_MAX: f64 = 10.0;

/// 一格鼠标滚轮折算的像素（X11 / Wayland 一格 = 3 行 × 50px；触控板按真实增量折算）
pub const WHEEL_NOTCH_PX: f64 = 150.0;
/// 一格滚轮的缩放倍率（比固定 1.25 细腻；触控板的小增量也连续可感）
pub const WHEEL_ZOOM_PER_NOTCH: f64 = 1.2;

/// 「适应窗口」的绝对缩放系数（相对原图；小图不放大）。
pub fn preview_fit(container: Vec2, natural: Vec2) -> f64 {
    fit_scale(
        (container.0 - PREVIEW_PAD * 2.0).max(1.0),
        (container.1 - PREVIEW_PAD * 2.0).max(1.0),
        natural.0,
        natural.1,
    )
}

/// `preview_zoom` 口径 → 相对「适应窗口」的缩放倍率。
///
/// 口径：`0.0` = 1:1 原图（**哨兵**）、`1.0` = 适应窗口、其余 = `fit × 值`。
/// `0.0` 的真实倍率是 `1 / fit`，**不是 1**——旧实现按键位 / 滚轮一律按 1.0 算，
/// 于是「1:1 时按 +」落到 `fit × 1.25`（大图比 1:1 小一大截，图反而缩了），
/// 这正是「放大缩小不舒畅」的来源之一。
pub fn effective_zoom(preview_zoom: f64, fit: f64) -> f64 {
    if preview_zoom == 0.0 {
        if fit > 0.0 { 1.0 / fit } else { 1.0 }
    } else {
        preview_zoom
    }
}

/// 相对倍率 → `preview_zoom` 口径（落在「适应窗口」/「1:1」附近就吸附回哨兵值：
/// 渲染层据此决定「适应」标签与是否切原图）。
pub fn encode_zoom(zoom: f64, fit: f64) -> f64 {
    if (zoom - 1.0).abs() < 1e-3 {
        return 1.0;
    }
    if fit > 0.0 && (zoom - 1.0 / fit).abs() < 1e-3 {
        return 0.0;
    }
    zoom
}

/// 「主体框居中」（Z）：把归一化检测框放大到视口 `SUBJECT_FILL` 并居中。
///
/// 返回 `(新的 preview_zoom, 新的 pan)`，口径与其余预览函数一致：
/// `pan` 是相对「居中偏移」的平移（见 `preview_center_offset`），
/// `preview_zoom` 走 `encode_zoom`（落在适应窗口 / 1:1 附近时吸附回哨兵值，
/// 渲染层据此决定标签与是否切原图）。
///
/// `bbox` 是 `(x1, y1, x2, y2)` 归一化 0-1（与 `meta.taxon_bbox` 同源）。
/// 倍率按 `zoom_bounds(fit)` 夹紧（主体极小、原图极大时不会放出超上限的 zoom），
/// pan 按 `clamp_pan_axis` 收边（照片边缘不会被拉进视口），因此
/// 画面角落的小主体可能无法真正居中——这与手动平移的边界行为一致。
/// 尺寸或 bbox 退化时返回 `None`（调用方保持现状）。
pub fn subject_center_transform(
    bbox: (f64, f64, f64, f64),
    natural: Vec2,
    container: Vec2,
    fit: f64,
) -> Option<(f64, Vec2)> {
    let (x1, y1, x2, y2) = bbox;
    let bw01 = (x2 - x1).abs();
    let bh01 = (y2 - y1).abs();
    if bw01 <= 0.0 || bh01 <= 0.0 {
        return None;
    }
    if natural.0 <= 0.0 || natural.1 <= 0.0 || container.0 <= 0.0 || container.1 <= 0.0 || fit <= 0.0 {
        return None;
    }
    // 检测框在原图上的像素尺寸
    let bw = bw01 * natural.0;
    let bh = bh01 * natural.1;
    // 绝对倍率：让框刚好占视口 70%
    let wanted = (container.0 * SUBJECT_FILL / bw).min(container.1 * SUBJECT_FILL / bh);
    let (lo, hi) = zoom_bounds(fit);
    let zoom = (wanted / fit).clamp(lo, hi);
    let scale = zoom * fit;
    let disp = (natural.0 * scale, natural.1 * scale);
    // 框中心落到视口中心：origin = center_offset + pan，屏幕坐标 = origin + 原图坐标 × scale
    let cx = (x1 + x2) / 2.0 * natural.0;
    let cy = (y1 + y2) / 2.0 * natural.1;
    let pan_x = container.0 / 2.0 - preview_center_offset(disp.0, container.0) - cx * scale;
    let pan_y = container.1 / 2.0 - preview_center_offset(disp.1, container.1) - cy * scale;
    Some((
        encode_zoom(zoom, fit),
        (
            clamp_pan_axis(disp.0, container.0, pan_x),
            clamp_pan_axis(disp.1, container.1, pan_y),
        ),
    ))
}

/// 缩放倍率的上下限：至少让「适应窗口」(1) 与「1:1」(1/fit) 都落在范围内
/// ——超大原图的 1:1 倍数可能超过 10，不能按 10 封顶。
pub fn zoom_bounds(fit: f64) -> (f64, f64) {
    let one_to_one = if fit > 0.0 { 1.0 / fit } else { 1.0 };
    (ZOOM_MIN, ZOOM_MAX.max(one_to_one))
}

/// 缩放一步（工具栏 +/−、键位 =/−）→ 新的 `preview_zoom`。
pub fn zoom_step(preview_zoom: f64, fit: f64, factor: f64) -> f64 {
    let (lo, hi) = zoom_bounds(fit);
    encode_zoom(
        (effective_zoom(preview_zoom, fit) * factor).clamp(lo, hi),
        fit,
    )
}

/// 滚轮增量（px，正 = 向上滚 = 放大）→ 缩放倍率。
///
/// 指数映射：一格（150px）正好是 `WHEEL_ZOOM_PER_NOTCH`，触控板每帧几十像素
/// 就是几个百分点——连续、不跳。
pub fn wheel_zoom_factor(wheel_px: f64) -> f64 {
    WHEEL_ZOOM_PER_NOTCH.powf(wheel_px / WHEEL_NOTCH_PX)
}

/// 以**光标**为锚点连续缩放：返回 `(新的 preview_zoom, 新的 pan)`。
///
/// `disp` / `container` / `pan` / `cursor` 必须同处一个坐标系（视口容器口径）：
/// `cursor` 是光标在视口内的位置，`pan` 是当前平移。锚点由 `pan_after_cursor_zoom`
/// 保证（光标下的那个图像点在缩放前后不动），结果按 `clamp_pan_axis` 收边
/// （图片边缘不会被拉进视口内）。尺寸不合法时返回 `None`。
pub fn cursor_zoom(
    preview_zoom: f64,
    fit: f64,
    disp: Vec2,
    container: Vec2,
    pan: Vec2,
    cursor: Vec2,
    factor: f64,
) -> Option<(f64, Vec2)> {
    if disp.0 <= 0.0 || disp.1 <= 0.0 || container.0 <= 0.0 || container.1 <= 0.0 {
        return None;
    }
    let current = effective_zoom(preview_zoom, fit);
    if current <= 0.0 || !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    let (lo, hi) = zoom_bounds(fit);
    let target = (current * factor).clamp(lo, hi);
    let applied = target / current;
    let new_disp = (disp.0 * applied, disp.1 * applied);
    let new_pan = pan_after_cursor_zoom(disp, new_disp, container, pan, cursor);
    Some((
        encode_zoom(target, fit),
        (
            clamp_pan_axis(new_disp.0, container.0, new_pan.0),
            clamp_pan_axis(new_disp.1, container.1, new_pan.1),
        ),
    ))
}

/// 显示尺寸是否已超过母版可用像素——超过就该换真原图，否则只是在放大母版。
///
/// 母版长边固定为 `master_long`（RAW 走 `MASTER_SIZE`）；1:1 属于此列
/// （显示尺寸 = EXIF 自然尺寸，远超母版），高倍放大同理。
pub fn exceeds_master_res(disp: Vec2, master_long: u32) -> bool {
    disp.0.max(disp.1) > f64::from(master_long)
}

/// 常规图（JPG 等）是否该换成**全分辨率原文件**当显示源。
///
/// 两条并列的判据（任一成立就要原文件）：
/// 1. **显示像素超过母版**（高倍放大、大图的 1:1）——那种尺寸下母版只是被放大；
/// 2. `at_one_to_one`：用户显式要 1:1（哨兵 `preview_zoom == 0.0`）——即使原图不大
///    也给真正的原文件：母版是**重新编码**过的 JPEG，1:1 看母版有再压缩损失。
///
/// 旧实现**只认**第 2 条，而滚轮是 1.2× 一格的连续缩放、落进哨兵那点容差几乎不可能，
/// 于是 1:1 以上到母版之间的每一档看到的都是放大的 2560 母版——用户报的
/// 「JPG 的解码不是全分辨率」。`original_exists` = 原文件确实在盘上（可能有失踪文件）；
/// 有调整时不切，原文件没有烘焙参数，切过去会静默丢掉调整效果。
pub fn wants_original(
    is_raw: bool,
    disp: Vec2,
    master_long: u32,
    original_exists: bool,
    adjust_active: bool,
    at_one_to_one: bool,
) -> bool {
    !is_raw
        && original_exists
        && !adjust_active
        && (at_one_to_one || exceeds_master_res(disp, master_long))
}

/// RAW 是否需要后台全尺寸母版（渲染层解不了 RAW，不能直接渲染原文件）
pub fn wants_raw_full(is_raw: bool, disp: Vec2, master_long: u32, adjust_active: bool) -> bool {
    is_raw && !adjust_active && exceeds_master_res(disp, master_long)
}

/// 适应缩放系数（fit）：图片完整放入容器，小图不放大（上限 1.0）
pub fn fit_scale(container_w: f64, container_h: f64, img_w: f64, img_h: f64) -> f64 {
    if img_w <= 0.0 || img_h <= 0.0 {
        return 1.0;
    }
    (container_w / img_w).min(container_h / img_h).min(1.0)
}

/// 框选拖拽 → 图片归一化 bbox（0-1，左上/右下规范化）。
///
/// **两个坐标必须锚在同一个元素上**：
/// - `start_window` / `end_window`：GPUI 鼠标事件的 `position`，是**窗口**坐标
///   （gpui 原文：“The position of the mouse on the window”）；
/// - `image_rect`：**图片显示 div 在窗口里的 bounds** `(x, y, w, h)`，由该 div 自己的
///   `on_prepaint` 实测；叠加框就是这个 div 的绝对定位子节点 → 同坐标系。
///
/// 这样写就不需要知道「视口在窗口里的位置」「图片在视口里的居中/平移偏移」这些中间量
/// （踩过的坑：直接把鼠标的窗口坐标当视口坐标用，框会整体偏移「左活动栏 + 左停靠区 +
/// 顶栏」两三百像素——用 `preview_viewport_origin` 补一层也能对，但多一个可能错的假设；
/// 锚在同一个元素上则由构造保证对齐）。
///
/// 超出显示区的部分夹到 0-1（框选可以拖到图外，不应产生越界 bbox）。
/// `image_rect` 宽或高 <= 0（图片未就绪/未布局）时返回 None。
pub fn region_bbox_from_drag(
    start_window: Vec2,
    end_window: Vec2,
    image_rect: (f64, f64, f64, f64),
) -> Option<photo_domain::BBox> {
    let (origin_x, origin_y, disp_w, disp_h) = image_rect;
    if disp_w <= 0.0 || disp_h <= 0.0 {
        return None;
    }
    let norm = |v: f64, off: f64, d: f64| ((v - off) / d).clamp(0.0, 1.0) as f32;
    let (x1, x2) = {
        let (a, b) = (
            norm(start_window.0, origin_x, disp_w),
            norm(end_window.0, origin_x, disp_w),
        );
        if a <= b { (a, b) } else { (b, a) }
    };
    let (y1, y2) = {
        let (a, b) = (
            norm(start_window.1, origin_y, disp_h),
            norm(end_window.1, origin_y, disp_h),
        );
        if a <= b { (a, b) } else { (b, a) }
    };
    Some(photo_domain::BBox::new(x1, y1, x2, y2))
}
