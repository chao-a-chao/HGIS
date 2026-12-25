//! 字形 SDF（有符号距离场）生成（T0036）。
//!
//! 输入为 swash 光栅化的 8-bit 覆盖率掩膜，输出带边缘外扩（默认 4px）的 8-bit SDF 位图：
//! - 编码：`value = 128 + 127 × clamp(d / spread, -1, 1)`（`d` 为到字形轮廓的有符号距离，
//!   字形内部为正、外部为负，单位为基础字号像素；`128` 即轮廓边缘）；
//! - 解码：`d = (value / 255 - 0.5) × 2 × spread`；
//! - 距离变换采用 Felzenszwalb–Huttenlocher 精确欧氏距离变换（O(N)），对边界像素用
//!   swash 覆盖率做亚像素修正（`d = alpha / 255 - 0.5`）。
//!
//! 着色器按屏幕空间导数 `fwidth` 做 `smoothstep(0.5 - w, 0.5 + w, sdf)` 抗锯齿，
//! 因此同一份 SDF 字形可在任意缩放/旋转下保持平滑边缘（无锯齿、无位图放大块状感）。

use hgis_core::{HgisError, Result};

/// 默认 SDF 边缘外扩（像素）：字形轮廓两侧各保留 4px 的距离信息。
pub const DEFAULT_SPREAD: f32 = 4.0;
/// 8-bit SDF 的边缘值（归一化 `0.5 → 128`）。
pub const EDGE_VALUE: u8 = 128;
/// 距离变换中代替无穷大的有限大值（平方距离，开方后约 1e6 像素，远超任何 spread）。
const BIG: f64 = 1.0e12;
/// 允许的最大外扩（像素）。
pub const MAX_SPREAD: f32 = 32.0;

/// 带边缘外扩的 8-bit SDF 位图。
#[derive(Debug, Clone, PartialEq)]
pub struct SdfBitmap {
    /// 位图宽度（含两侧外扩 padding）。
    pub width: u32,
    /// 位图高度（含上下外扩 padding）。
    pub height: u32,
    /// 边缘外扩（像素），决定距离编码范围 `[-spread, +spread]`。
    pub spread: f32,
    /// 行优先 SDF 像素（`width × height` 字节；0 = 远外部，128 = 边缘，255 = 远内部）。
    pub data: Vec<u8>,
}

impl SdfBitmap {
    /// 空位图（空字形/空格使用；`width = height = 0`）。
    pub fn blank(spread: f32) -> Self {
        Self {
            width: 0,
            height: 0,
            spread,
            data: Vec::new(),
        }
    }

    /// 由覆盖率掩膜（`width × height`，行优先，0 = 背景、255 = 完全覆盖）生成 SDF 位图。
    ///
    /// 输出尺寸为 `(width + 2·pad) × (height + 2·pad)`，其中 `pad = ceil(spread)`；
    /// 外扩区域按距离衰减，最外圈为 0（远外部）。
    pub fn from_alpha(width: u32, height: u32, alpha: &[u8], spread: f32) -> Result<Self> {
        validate_spread(spread)?;
        if width == 0 || height == 0 {
            return Err(HgisError::InvalidInput(format!(
                "SDF 掩膜尺寸无效: {width}×{height}"
            )));
        }
        let expected = width as usize * height as usize;
        if alpha.len() != expected {
            return Err(HgisError::InvalidInput(format!(
                "SDF 掩膜数据长度不匹配: 期望 {expected}，实际 {}",
                alpha.len()
            )));
        }
        let pad = spread.ceil() as u32;
        let out_w = width + 2 * pad;
        let out_h = height + 2 * pad;
        let n = out_w as usize * out_h as usize;

        // 外扩画布上的二值内部掩膜（padding 视为外部）。
        let mut inside = vec![false; n];
        for y in 0..height {
            for x in 0..width {
                let a = alpha[(y * width + x) as usize];
                if a >= 128 {
                    let px = (x + pad) as usize;
                    let py = (y + pad) as usize;
                    inside[py * out_w as usize + px] = true;
                }
            }
        }
        let outside: Vec<bool> = inside.iter().map(|&v| !v).collect();
        let dist_to_outside = squared_edt(&outside, out_w as usize, out_h as usize);
        let dist_to_inside = squared_edt(&inside, out_w as usize, out_h as usize);

        let spread_f = f64::from(spread);
        let mut data = vec![0u8; n];
        for y in 0..out_h {
            for x in 0..out_w {
                let index = (y * out_w + x) as usize;
                let inside_px = inside[index];
                let mut distance = if inside_px {
                    dist_to_outside[index].sqrt() - 0.5
                } else {
                    -(dist_to_inside[index].sqrt() - 0.5)
                };
                // 掩膜内部分覆盖像素：用 swash 抗锯齿覆盖率做亚像素修正。
                if x >= pad && y >= pad && x < pad + width && y < pad + height {
                    let a = alpha[((y - pad) * width + (x - pad)) as usize];
                    if a > 0 && a < 255 {
                        distance = f64::from(a) / 255.0 - 0.5;
                    }
                }
                data[index] = encode_distance(distance, spread_f);
            }
        }
        Ok(Self {
            width: out_w,
            height: out_h,
            spread,
            data,
        })
    }

    /// 外扩 padding 像素数（`ceil(spread)`）。
    pub fn pad(&self) -> u32 {
        self.spread.ceil() as u32
    }

    /// 是否为空位图（无像素数据）。
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.data.is_empty()
    }

    /// 是否含墨迹（存在内部像素 `> 128`）。
    pub fn has_ink(&self) -> bool {
        self.data.iter().any(|&v| v > EDGE_VALUE)
    }

    /// 读取像素（越界返回 `None`）。
    pub fn value_at(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.data.get((y * self.width + x) as usize).copied()
    }

    /// 解码像素对应的有符号距离（基础字号像素，内部为正）。
    pub fn distance_at(&self, x: u32, y: u32) -> Option<f32> {
        self.value_at(x, y).map(|v| self.decode(v))
    }

    /// 把 8-bit 值解码为有符号距离（基础字号像素）。
    pub fn decode(&self, value: u8) -> f32 {
        (f32::from(value) / 255.0 - 0.5) * 2.0 * self.spread
    }

    /// 双线性采样（`u`、`v` 归一化到 `[0,1]`，像素中心位于 `(x+0.5)/width`）。
    ///
    /// 返回归一化 SDF 值（0..=1，`0.5` 为轮廓边缘）；越界坐标钳制到边缘，
    /// 空位图返回 0（远外部）。
    pub fn sample(&self, u: f32, v: f32) -> f32 {
        if self.is_empty() {
            return 0.0;
        }
        let x = u.clamp(0.0, 1.0) * self.width as f32 - 0.5;
        let y = v.clamp(0.0, 1.0) * self.height as f32 - 0.5;
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let fetch = |ix: i32, iy: i32| -> f32 {
            let cx = ix.clamp(0, self.width as i32 - 1) as u32;
            let cy = iy.clamp(0, self.height as i32 - 1) as u32;
            f32::from(self.value_at(cx, cy).unwrap_or(0)) / 255.0
        };
        let top = fetch(x0, y0) * (1.0 - fx) + fetch(x0 + 1, y0) * fx;
        let bottom = fetch(x0, y0 + 1) * (1.0 - fx) + fetch(x0 + 1, y0 + 1) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// 校验 SDF 外扩参数：有限且位于 `(0, MAX_SPREAD]`。
pub fn validate_spread(spread: f32) -> Result<()> {
    if !spread.is_finite() || spread <= 0.0 || spread > MAX_SPREAD {
        return Err(HgisError::InvalidInput(format!(
            "SDF 外扩无效: {spread}（需在 0..={MAX_SPREAD} 像素内）"
        )));
    }
    Ok(())
}

/// 把有符号距离（基础字号像素）编码为 8-bit SDF 值（`spread` 为外扩像素）。
pub fn encode_distance(distance: f64, spread: f64) -> u8 {
    let t = (distance / spread * 0.5 + 0.5).clamp(0.0, 1.0);
    (t * 255.0).round() as u8
}

/// 8-bit SDF 值对应的归一化覆盖度（`smoothstep` 抗锯齿，参考 CPU 实现）。
///
/// - `sdf_value`：归一化 SDF 值（0..=1，0.5 为边缘）；
/// - `spread`：SDF 外扩（基础字号像素）；
/// - `screen_scale`：屏幕像素 / 基础字号像素（放大 > 1，缩小 < 1）。
///
/// 抗锯齿带宽固定为 1 个屏幕像素：在 SDF 归一化单位中半宽为 `0.5 / (spread × screen_scale)`。
pub fn aa_coverage(sdf_value: f32, spread: f32, screen_scale: f32) -> f32 {
    let scale = screen_scale.max(1e-4);
    let w = (0.5 / (spread * scale)).max(1e-4);
    smoothstep(0.5 - w, 0.5 + w, sdf_value)
}

/// 标准 `smoothstep`（`edge0 < edge1`）。
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 精确欧氏平方距离变换：返回每个像素到最近 `feature` 像素中心的平方距离。
///
/// 采用 Felzenszwalb–Huttenlocher 一维抛物线下包络算法，先列后行两趟完成（O(N)）。
fn squared_edt(feature: &[bool], width: usize, height: usize) -> Vec<f64> {
    let n = width * height;
    debug_assert_eq!(feature.len(), n);
    let mut columns = vec![0.0f64; n];
    let mut column_f = vec![0.0f64; height];
    let mut column_out = vec![0.0f64; height];
    let mut v = vec![0usize; height.max(width)];
    let mut z = vec![0.0f64; height.max(width) + 1];

    for x in 0..width {
        for y in 0..height {
            column_f[y] = if feature[y * width + x] { 0.0 } else { BIG };
        }
        edt_1d(&column_f, &mut column_out, &mut v, &mut z);
        for y in 0..height {
            columns[y * width + x] = column_out[y];
        }
    }

    let mut out = vec![0.0f64; n];
    let mut row_f = vec![0.0f64; width];
    let mut row_out = vec![0.0f64; width];
    for y in 0..height {
        row_f.copy_from_slice(&columns[y * width..(y + 1) * width]);
        edt_1d(&row_f, &mut row_out, &mut v, &mut z);
        out[y * width..(y + 1) * width].copy_from_slice(&row_out);
    }
    out
}

/// 一维平方距离变换：`out[q] = min_p (f[p] + (q - p)^2)`。
fn edt_1d(f: &[f64], out: &mut [f64], v: &mut [usize], z: &mut [f64]) {
    let n = f.len();
    debug_assert!(out.len() == n && v.len() >= n && z.len() > n);
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f64::NEG_INFINITY;
    z[1] = f64::INFINITY;
    for q in 1..n {
        let mut s;
        loop {
            let r = v[k];
            s = ((f[q] + (q * q) as f64) - (f[r] + (r * r) as f64)) / (2.0 * (q as f64 - r as f64));
            if s <= z[k] && k > 0 {
                k -= 1;
            } else {
                break;
            }
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f64::INFINITY;
    }
    k = 0;
    for (q, slot) in out.iter_mut().enumerate().take(n) {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let r = v[k];
        let d = q as f64 - r as f64;
        *slot = d * d + f[r];
    }
}
