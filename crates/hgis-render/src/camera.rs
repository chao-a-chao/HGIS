//! 相机与坐标变换（T0031）：平移/缩放/旋转、屏幕↔地图坐标、origin rebasing、视口范围与比例尺换算。
//!
//! 坐标约定：
//! - 地图坐标：CRS 平面坐标（x 向东、y 向北，单位由 CRS 决定，例如米）。
//! - 屏幕坐标：视口物理像素，原点在视口**左上角**，x 向右、y 向下。
//! - 相机状态：`center`（视口中心的地图坐标，`f64`）、`viewport`（物理像素宽高）、
//!   `scale`（每地图单位对应的屏幕像素数）、`rotation`（地图顺时针旋转角，弧度，0 为北朝上）。
//! - 变换公式（令 `c = cos(rotation)`、`s = sin(rotation)`，局部向量 `d = 地图坐标 - center`）：
//!   `screen_x = viewport_w / 2 + (d.x * c + d.y * s) * scale`；
//!   `screen_y = viewport_h / 2 + (d.x * s - d.y * c) * scale`。
//!   逆变换矩阵与正变换相同（`M = [[c, s], [s, -c]]`，`M² = I`）。
//!
//! Origin rebasing：渲染顶点使用相对 `origin` 的局部坐标（`f32`）：
//! `local = world - origin`。`origin` 尽可能贴近视口中心（在 `center` 离开当前视口对角线范围时
//! 自动重置为 `center`），使局部坐标量级约为「视口像素 / scale」，`f32` 相对误差约 `1e-7`，
//! 映射到屏幕的抖动在 `1e-4` 像素量级；即使高斯-克吕格 8 位带号东坐标（如 38,512,345.6789）
//! 也不会因 `f32` 量化产生可见抖动。

use hgis_core::{HgisError, Result};
use hgis_geom::Extent;

/// 最小缩放（每地图单位像素数）。
pub const MIN_SCALE: f64 = 1.0e-12;
/// 最大缩放（每地图单位像素数）。
pub const MAX_SCALE: f64 = 1.0e12;
/// 英寸到米的精确换算（用于比例尺分母换算）。
pub const METERS_PER_INCH: f64 = 0.0254;

fn validate_finite(name: &str, value: f64) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(HgisError::InvalidInput(format!(
            "相机参数 {name} 必须为有限数，实际 {value}"
        )))
    }
}

fn validate_positive(name: &str, value: f64) -> Result<f64> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(HgisError::InvalidInput(format!(
            "相机参数 {name} 必须为有限正数，实际 {value}"
        )))
    }
}

/// 归一化角度到 `(-π, π]`。
fn normalize_angle(angle: f64) -> f64 {
    let mut value = angle % std::f64::consts::TAU;
    if value > std::f64::consts::PI {
        value -= std::f64::consts::TAU;
    }
    if value <= -std::f64::consts::PI {
        value += std::f64::consts::TAU;
    }
    value
}

/// 2D 地图相机。
#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    center: [f64; 2],
    viewport: [f64; 2],
    scale: f64,
    rotation: f64,
    origin: [f64; 2],
}

impl Camera {
    /// 新建相机：中心为给定地图坐标、视口为物理像素宽高；默认缩放 1（1 地图单位 = 1 像素）、旋转 0、原点即中心。
    pub fn new(
        center_x: f64,
        center_y: f64,
        viewport_width: f64,
        viewport_height: f64,
    ) -> Result<Self> {
        let center_x = validate_finite("center_x", center_x)?;
        let center_y = validate_finite("center_y", center_y)?;
        let viewport_width = validate_positive("viewport_width", viewport_width)?;
        let viewport_height = validate_positive("viewport_height", viewport_height)?;
        let center = [center_x, center_y];
        Ok(Self {
            center,
            viewport: [viewport_width, viewport_height],
            scale: 1.0,
            rotation: 0.0,
            origin: center,
        })
    }

    fn cos_sin(&self) -> (f64, f64) {
        let (sin, cos) = self.rotation.sin_cos();
        (cos, sin)
    }

    /// 视口中心的地图坐标。
    pub fn center(&self) -> [f64; 2] {
        self.center
    }

    /// 设置视口中心的地图坐标（超范围自动触发 origin rebasing）。
    pub fn set_center(&mut self, center_x: f64, center_y: f64) -> Result<()> {
        self.center = [
            validate_finite("center_x", center_x)?,
            validate_finite("center_y", center_y)?,
        ];
        self.maybe_rebase_origin();
        Ok(())
    }

    /// 视口尺寸（物理像素宽、高）。
    pub fn viewport(&self) -> [f64; 2] {
        self.viewport
    }

    /// 设置视口尺寸（物理像素宽高，须为有限正数）。
    pub fn set_viewport(&mut self, width: f64, height: f64) -> Result<()> {
        self.viewport = [
            validate_positive("viewport_width", width)?,
            validate_positive("viewport_height", height)?,
        ];
        self.maybe_rebase_origin();
        Ok(())
    }

    /// 缩放（每地图单位对应的屏幕像素数）。
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// 设置缩放（钳制到 [`MIN_SCALE`, `MAX_SCALE`]；非有限或非正数报错）。
    pub fn set_scale(&mut self, scale: f64) -> Result<()> {
        let scale = validate_positive("scale", scale)?;
        self.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        self.maybe_rebase_origin();
        Ok(())
    }

    /// 分辨率：每个屏幕像素对应的地图单位数（`1 / scale`）。
    pub fn resolution(&self) -> f64 {
        1.0 / self.scale
    }

    /// 旋转角（弧度，归一化到 `(-π, π]`，顺时针为正）。
    pub fn rotation(&self) -> f64 {
        self.rotation
    }

    /// 设置旋转角（弧度；非有限报错；归一化到 `(-π, π]`）。
    pub fn set_rotation(&mut self, radians: f64) -> Result<()> {
        self.rotation = normalize_angle(validate_finite("rotation", radians)?);
        Ok(())
    }

    /// 相对当前旋转角旋转（绕视口中心，中心地图坐标不变）。
    pub fn rotate_by(&mut self, delta: f64) -> Result<()> {
        let delta = validate_finite("rotation_delta", delta)?;
        self.rotation = normalize_angle(self.rotation + delta);
        Ok(())
    }

    /// 地图坐标 → 屏幕坐标（像素，左上原点）。
    pub fn world_to_screen(&self, world_x: f64, world_y: f64) -> (f64, f64) {
        let (cos, sin) = self.cos_sin();
        let dx = world_x - self.center[0];
        let dy = world_y - self.center[1];
        let x = (dx * cos + dy * sin) * self.scale + self.viewport[0] * 0.5;
        let y = (dx * sin - dy * cos) * self.scale + self.viewport[1] * 0.5;
        (x, y)
    }

    /// 屏幕坐标（像素）→ 地图坐标。
    pub fn screen_to_world(&self, screen_x: f64, screen_y: f64) -> (f64, f64) {
        let (cos, sin) = self.cos_sin();
        let u = (screen_x - self.viewport[0] * 0.5) / self.scale;
        let v = (screen_y - self.viewport[1] * 0.5) / self.scale;
        let dx = u * cos + v * sin;
        let dy = u * sin - v * cos;
        (self.center[0] + dx, self.center[1] + dy)
    }

    /// 地图坐标 → 渲染局部坐标（`f32`，相对 [`Camera::origin`]）。
    pub fn world_to_local(&self, world_x: f64, world_y: f64) -> [f32; 2] {
        [
            (world_x - self.origin[0]) as f32,
            (world_y - self.origin[1]) as f32,
        ]
    }

    /// 渲染局部坐标 → 地图坐标（`f64`）。
    pub fn local_to_world(&self, local_x: f32, local_y: f32) -> (f64, f64) {
        (
            self.origin[0] + f64::from(local_x),
            self.origin[1] + f64::from(local_y),
        )
    }

    /// 渲染局部坐标 → 屏幕坐标（与 `world_to_screen` 的差异仅来自 `f32` 局部坐标量化）。
    pub fn local_to_screen(&self, local_x: f32, local_y: f32) -> (f64, f64) {
        let (cos, sin) = self.cos_sin();
        let dx = f64::from(local_x) - (self.center[0] - self.origin[0]);
        let dy = f64::from(local_y) - (self.center[1] - self.origin[1]);
        let x = (dx * cos + dy * sin) * self.scale + self.viewport[0] * 0.5;
        let y = (dx * sin - dy * cos) * self.scale + self.viewport[1] * 0.5;
        (x, y)
    }

    /// 当前 origin rebasing 原点（世界坐标）。
    pub fn origin(&self) -> [f64; 2] {
        self.origin
    }

    /// 立即把 origin 重置为视口中心（世界坐标）。
    pub fn rebase_origin(&mut self) {
        self.origin = self.center;
    }

    /// 当前视口对角线在当前缩放下对应的地图长度（origin rebasing 阈值）。
    pub fn viewport_world_diagonal(&self) -> f64 {
        self.viewport[0].hypot(self.viewport[1]) / self.scale
    }

    fn maybe_rebase_origin(&mut self) {
        let threshold = self.viewport_world_diagonal();
        let drift = (self.center[0] - self.origin[0]).hypot(self.center[1] - self.origin[1]);
        if !drift.is_finite() || drift > threshold {
            self.origin = self.center;
        }
    }

    /// 按屏幕像素平移视图（`dx` 向右、`dy` 向下为正，表示**拖动地图内容**的屏幕位移；
    /// 地图中心随之反向移动相同的地图向量）。
    pub fn pan_by_pixels(&mut self, dx: f64, dy: f64) -> Result<()> {
        let dx = validate_finite("pan_dx", dx)?;
        let dy = validate_finite("pan_dy", dy)?;
        let (cos, sin) = self.cos_sin();
        let world_dx = (dx * cos + dy * sin) / self.scale;
        let world_dy = (dx * sin - dy * cos) / self.scale;
        self.center[0] -= world_dx;
        self.center[1] -= world_dy;
        self.maybe_rebase_origin();
        Ok(())
    }

    /// 以指定屏幕像素为锚点缩放（锚点下的地图坐标保持不动；`factor > 1` 放大）。
    pub fn zoom_at(&mut self, factor: f64, screen_x: f64, screen_y: f64) -> Result<()> {
        let factor = validate_positive("zoom_factor", factor)?;
        let screen_x = validate_finite("screen_x", screen_x)?;
        let screen_y = validate_finite("screen_y", screen_y)?;
        let anchor = self.screen_to_world(screen_x, screen_y);
        let new_scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let (cos, sin) = self.cos_sin();
        let u = screen_x - self.viewport[0] * 0.5;
        let v = screen_y - self.viewport[1] * 0.5;
        let offset_x = (u * cos + v * sin) / new_scale;
        let offset_y = (u * sin - v * cos) / new_scale;
        self.scale = new_scale;
        self.center = [anchor.0 - offset_x, anchor.1 - offset_y];
        self.maybe_rebase_origin();
        Ok(())
    }

    /// 以视口中心为锚点缩放。
    pub fn zoom_by(&mut self, factor: f64) -> Result<()> {
        let (width, height) = (self.viewport[0] * 0.5, self.viewport[1] * 0.5);
        self.zoom_at(factor, width, height)
    }

    /// 当前视口覆盖的地图范围（四角变换后的外包矩形；旋转时返回轴对齐外包框）。
    pub fn visible_extent(&self) -> Option<Extent> {
        let corners = [
            (0.0, 0.0),
            (self.viewport[0], 0.0),
            (0.0, self.viewport[1]),
            (self.viewport[0], self.viewport[1]),
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (screen_x, screen_y) in corners {
            let (world_x, world_y) = self.screen_to_world(screen_x, screen_y);
            min_x = min_x.min(world_x);
            min_y = min_y.min(world_y);
            max_x = max_x.max(world_x);
            max_y = max_y.max(world_y);
        }
        Extent::new(min_x, min_y, max_x, max_y).ok()
    }

    /// 比例尺分母 `N`（1:N）：给定屏幕 DPI 与一个地图单位对应的米数
    /// （投影坐标通常为 1.0；经纬度坐标不适用）。
    ///
    /// `N = (1 / scale) × map_units_to_meters × dpi / 0.0254`。
    pub fn scale_denominator(&self, dpi: f64, map_units_to_meters: f64) -> Result<f64> {
        let dpi = validate_positive("dpi", dpi)?;
        let unit = validate_positive("map_units_to_meters", map_units_to_meters)?;
        let denominator = self.resolution() * unit * dpi / METERS_PER_INCH;
        if !denominator.is_finite() || denominator <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "比例尺分母无效: {denominator}"
            )));
        }
        Ok(denominator)
    }

    /// 按比例尺分母设置缩放：`scale = map_units_to_meters × dpi / (denominator × 0.0254)`。
    pub fn set_scale_denominator(
        &mut self,
        denominator: f64,
        dpi: f64,
        map_units_to_meters: f64,
    ) -> Result<()> {
        let denominator = validate_positive("denominator", denominator)?;
        let dpi = validate_positive("dpi", dpi)?;
        let unit = validate_positive("map_units_to_meters", map_units_to_meters)?;
        let scale = unit * dpi / (denominator * METERS_PER_INCH);
        self.set_scale(scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(left: f64, right: f64, tolerance: f64) -> bool {
        (left - right).abs() <= tolerance
    }

    fn configured_camera(
        center_x: f64,
        center_y: f64,
        width: f64,
        height: f64,
        scale: f64,
        rotation: f64,
    ) -> Camera {
        let mut camera = Camera::new(center_x, center_y, width, height).expect("相机");
        camera.set_scale(scale).expect("缩放");
        camera.set_rotation(rotation).expect("旋转");
        camera
    }

    #[test]
    fn camera_defaults_validation_and_basic_projection() {
        let camera = Camera::new(1000.0, 2000.0, 800.0, 600.0).expect("相机");
        assert_eq!(camera.center(), [1000.0, 2000.0]);
        assert_eq!(camera.viewport(), [800.0, 600.0]);
        assert_eq!(camera.scale(), 1.0);
        assert_eq!(camera.resolution(), 1.0);
        assert_eq!(camera.rotation(), 0.0);
        assert_eq!(camera.origin(), [1000.0, 2000.0]);
        assert_eq!(camera.viewport_world_diagonal(), 1000.0);

        // 北朝上：中心映射到视口中心；东为 +x，北为 -y
        assert_eq!(camera.world_to_screen(1000.0, 2000.0), (400.0, 300.0));
        assert_eq!(camera.world_to_screen(1100.0, 2000.0), (500.0, 300.0));
        assert_eq!(camera.world_to_screen(1000.0, 2100.0), (400.0, 200.0));
        assert_eq!(camera.screen_to_world(500.0, 200.0), (1100.0, 2100.0));
        assert_eq!(
            camera.visible_extent().expect("范围").to_array(),
            [600.0, 1700.0, 1400.0, 2300.0]
        );

        // 参数校验
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(Camera::new(invalid, 0.0, 100.0, 100.0).is_err());
            assert!(Camera::new(0.0, invalid, 100.0, 100.0).is_err());
            assert!(Camera::new(0.0, 0.0, invalid, 100.0).is_err());
            assert!(Camera::new(0.0, 0.0, 100.0, invalid).is_err());
            let mut camera = Camera::new(0.0, 0.0, 100.0, 100.0).expect("相机");
            assert!(camera.set_scale(invalid).is_err());
            assert!(camera.set_rotation(invalid).is_err());
            assert!(camera.set_center(invalid, 0.0).is_err());
            assert!(camera.set_center(0.0, invalid).is_err());
            assert!(camera.set_viewport(invalid, 100.0).is_err());
            assert!(camera.pan_by_pixels(invalid, 0.0).is_err());
            assert!(camera.zoom_at(2.0, invalid, 0.0).is_err());
            assert!(camera.rotate_by(invalid).is_err());
            assert!(camera.scale_denominator(invalid, 1.0).is_err());
            assert!(camera.scale_denominator(96.0, invalid).is_err());
            assert!(camera.set_scale_denominator(1000.0, invalid, 1.0).is_err());
        }
        let mut camera = Camera::new(0.0, 0.0, 100.0, 100.0).expect("相机");
        assert!(camera.set_scale(0.0).is_err());
        assert!(camera.set_scale(-1.0).is_err());
        assert!(camera.set_viewport(0.0, 100.0).is_err());
        assert!(camera.set_viewport(100.0, -1.0).is_err());
        assert!(camera.zoom_at(0.0, 10.0, 10.0).is_err());
        assert!(camera.zoom_at(-2.0, 10.0, 10.0).is_err());
        assert!(camera.scale_denominator(0.0, 1.0).is_err());
        assert!(camera.scale_denominator(96.0, 0.0).is_err());
        assert!(camera.set_scale_denominator(0.0, 96.0, 1.0).is_err());
        // 缩放钳制
        camera.set_scale(1.0e300).expect("钳制到上限");
        assert_eq!(camera.scale(), MAX_SCALE);
        camera.set_scale(1.0e-300).expect("钳制到下限");
        assert_eq!(camera.scale(), MIN_SCALE);
    }

    #[test]
    fn camera_roundtrip_world_screen_across_scales_rotations_and_large_coordinates() {
        let centers = [
            (0.0, 0.0),
            (-1234.5, 6789.25),
            (38_512_345.678_9, 3_567_890.123_4), // 高斯-克吕格 8 位带号东坐标 + 北坐标
            (500_000.0, 4_500_000.0),
        ];
        let scales = [0.001, 0.05, 1.0, 7.5, 250.0, 10_000.0];
        let rotations = [
            -3.0,
            -std::f64::consts::FRAC_PI_2,
            -0.35,
            0.0,
            0.3,
            std::f64::consts::FRAC_PI_4,
            std::f64::consts::FRAC_PI_2,
            2.9,
        ];
        let viewports = [(800.0, 600.0), (1600.0, 1200.0), (97.0, 53.0)];
        let mut worst_roundtrip = 0.0f64;
        let mut worst_screen_roundtrip = 0.0f64;

        for (center_x, center_y) in centers {
            for &scale in &scales {
                for &rotation in &rotations {
                    for &(width, height) in &viewports {
                        let camera =
                            configured_camera(center_x, center_y, width, height, scale, rotation);
                        let offsets = [
                            (0.0, 0.0),
                            (1.0, 2.0),
                            (-37.25, 18.75),
                            (width * 0.5 / scale, 0.0),
                            (0.0, -height * 0.5 / scale),
                            (-(width * 0.45) / scale, (height * 0.45) / scale),
                            (width / scale, height / scale),
                        ];
                        for (offset_x, offset_y) in offsets {
                            let world_x = center_x + offset_x;
                            let world_y = center_y + offset_y;
                            let (screen_x, screen_y) = camera.world_to_screen(world_x, world_y);
                            let (back_x, back_y) = camera.screen_to_world(screen_x, screen_y);
                            let error_x = (back_x - world_x).abs() / camera.resolution();
                            let error_y = (back_y - world_y).abs() / camera.resolution();
                            worst_roundtrip = worst_roundtrip.max(error_x).max(error_y);

                            let (screen_back_x, screen_back_y) =
                                camera.world_to_screen(back_x, back_y);
                            worst_screen_roundtrip = worst_screen_roundtrip
                                .max((screen_back_x - screen_x).abs())
                                .max((screen_back_y - screen_y).abs());
                        }
                        // 视口中心始终映射到视口中心
                        let (cx, cy) = camera.world_to_screen(center_x, center_y);
                        assert!(approx(cx, width * 0.5, 1e-9));
                        assert!(approx(cy, height * 0.5, 1e-9));
                        // 屏幕中心反算回相机中心
                        let (wx, wy) = camera.screen_to_world(width * 0.5, height * 0.5);
                        assert!(approx(wx, center_x, 1e-9));
                        assert!(approx(wy, center_y, 1e-9));
                    }
                }
            }
        }
        assert!(
            worst_roundtrip < 1e-6,
            "往返误差应 < 1e-6 像素，实际 {worst_roundtrip:e}"
        );
        assert!(
            worst_screen_roundtrip < 1e-9,
            "屏幕往返误差应 < 1e-9 像素，实际 {worst_screen_roundtrip:e}"
        );
    }

    #[test]
    fn camera_zoom_keeps_anchor_and_rotation_keeps_center() {
        let camera = configured_camera(38_512_345.678_9, 3_567_890.123_4, 1200.0, 800.0, 2.5, 0.6);
        let cursor = (243.75, 571.25);
        let anchor = camera.screen_to_world(cursor.0, cursor.1);
        let mut zoomed = camera.clone();
        for factor in [2.0, 0.5, 4.0, 0.25] {
            zoomed
                .zoom_at(factor, cursor.0, cursor.1)
                .expect("锚点缩放");
            // 锚点地图坐标不动
            let world = zoomed.screen_to_world(cursor.0, cursor.1);
            let error_px = (world.0 - anchor.0).hypot(world.1 - anchor.1) / zoomed.resolution();
            assert!(error_px < 1e-6, "缩放后锚点漂移 {error_px:e} 像素");
            // 锚点仍映射回光标位置
            let (sx, sy) = zoomed.world_to_screen(anchor.0, anchor.1);
            assert!(approx(sx, cursor.0, 1e-6), "sx={sx}");
            assert!(approx(sy, cursor.1, 1e-6), "sy={sy}");
        }
        assert!(approx(
            zoomed.scale(),
            camera.scale() * 2.0 * 0.5 * 4.0 * 0.25,
            1e-9
        ));

        // 视口中心缩放：中心地图坐标不变
        let mut center_zoom = camera.clone();
        center_zoom.zoom_by(8.0).expect("中心缩放");
        assert_eq!(center_zoom.center(), camera.center());
        assert!(approx(center_zoom.scale(), camera.scale() * 8.0, 1e-9));

        // 旋转：中心不变，视口中心始终对应相机中心；屏幕像素下地图点绕中心旋转
        let mut rotated = camera.clone();
        let before = rotated.world_to_screen(camera.center()[0] + 10.0, camera.center()[1]);
        rotated
            .rotate_by(std::f64::consts::FRAC_PI_2)
            .expect("旋转");
        let after = rotated.world_to_screen(camera.center()[0] + 10.0, camera.center()[1]);
        let center_screen = (rotated.viewport()[0] * 0.5, rotated.viewport()[1] * 0.5);
        // 相对中心旋转 90°：向量 (before - center) 变为顺时针 90°
        let rx = before.0 - center_screen.0;
        let ry = before.1 - center_screen.1;
        assert!(approx(after.0 - center_screen.0, -ry, 1e-9));
        assert!(approx(after.1 - center_screen.1, rx, 1e-9));
        // 角度归一化
        let mut normalized = camera.clone();
        normalized
            .set_rotation(3.5 * std::f64::consts::PI)
            .expect("角度");
        assert!(normalized.rotation() <= std::f64::consts::PI);
        assert!(normalized.rotation() > -std::f64::consts::PI);
        // 旋转 90° 后轴对齐外包框交换宽高
        let mut extent_camera = configured_camera(0.0, 0.0, 800.0, 600.0, 1.0, 0.0);
        let unrotated = extent_camera.visible_extent().expect("范围");
        extent_camera
            .set_rotation(std::f64::consts::FRAC_PI_2)
            .expect("旋转");
        let rotated_extent = extent_camera.visible_extent().expect("范围");
        assert!(approx(rotated_extent.width(), unrotated.height(), 1e-9));
        assert!(approx(rotated_extent.height(), unrotated.width(), 1e-9));
        // 45° 旋转：外包框扩大为 (w + h)/√2
        extent_camera
            .set_rotation(std::f64::consts::FRAC_PI_4)
            .expect("旋转");
        let diagonal_extent = extent_camera.visible_extent().expect("范围");
        let expected = (800.0 + 600.0) / 2.0f64.sqrt();
        assert!(approx(diagonal_extent.width(), expected, 1e-9));
        assert!(approx(diagonal_extent.height(), expected, 1e-9));
    }

    #[test]
    fn camera_pan_follows_dragged_content() {
        let camera = configured_camera(1000.0, 2000.0, 800.0, 600.0, 2.0, 0.0);
        let point = (1050.0, 2060.0);
        let before = camera.world_to_screen(point.0, point.1);
        let mut panned = camera.clone();
        panned.pan_by_pixels(100.0, -50.0).expect("平移");
        let after = panned.world_to_screen(point.0, point.1);
        // 拖动地图内容 (100, -50)：该点的屏幕位置同步位移
        assert!(approx(after.0 - before.0, 100.0, 1e-9));
        assert!(approx(after.1 - before.1, -50.0, 1e-9));
        // 中心反向移动（北朝上：dx=100→center.x-50，dy=-50→center.y-25）
        assert!(approx(panned.center()[0], 950.0, 1e-9));
        assert!(approx(panned.center()[1], 1975.0, 1e-9));

        // 旋转相机下拖动：屏幕位移仍准确
        let mut rotated = configured_camera(1000.0, 2000.0, 800.0, 600.0, 3.0, 0.8);
        let before = rotated.world_to_screen(point.0, point.1);
        rotated.pan_by_pixels(-37.5, 21.25).expect("旋转平移");
        let after = rotated.world_to_screen(point.0, point.1);
        assert!(approx(after.0 - before.0, -37.5, 1e-9));
        assert!(approx(after.1 - before.1, 21.25, 1e-9));
    }

    #[test]
    fn camera_origin_rebasing_prevents_large_coordinate_jitter() {
        // 高斯-克吕格 8 位带号东坐标 + 北坐标（f32 在该量级的 ULP 为 4 米）
        let (center_x, center_y) = (38_512_345.678_9, 3_567_890.123_4);
        let mut camera = configured_camera(center_x, center_y, 1600.0, 1200.0, 10.0, 0.3);
        assert_eq!(camera.origin(), [center_x, center_y]);

        // 演示：直接把世界坐标转 f32 会造成数十像素误差（未 rebasing 的朴素做法）
        let probe = (center_x + 0.123_456, center_y - 0.234_567);
        let (screen_x, screen_y) = camera.world_to_screen(probe.0, probe.1);
        let naive_local = [probe.0 as f32, probe.1 as f32];
        let naive_dx = f64::from(naive_local[0]) - f64::from(center_x as f32);
        let naive_dy = f64::from(naive_local[1]) - f64::from(center_y as f32);
        let (naive_sin, naive_cos) = 0.3f64.sin_cos();
        let naive_x = (naive_dx * naive_cos + naive_dy * naive_sin) * 10.0 + 800.0;
        let naive_y = (naive_dx * naive_sin - naive_dy * naive_cos) * 10.0 + 600.0;
        let naive_error = (naive_x - screen_x).hypot(naive_y - screen_y);
        assert!(
            naive_error > 1.0,
            "朴素 f32 大坐标误差应显著（实际 {naive_error} 像素）"
        );

        // 启用 origin rebasing：局部坐标 f32 精度误差 < 1e-3 像素
        let local = camera.world_to_local(probe.0, probe.1);
        assert!(local[0].abs() < 1.0 && local[1].abs() < 1.0);
        let (rebased_x, rebased_y) = camera.local_to_screen(local[0], local[1]);
        let rebased_error = (rebased_x - screen_x).hypot(rebased_y - screen_y);
        assert!(
            rebased_error < 1e-3,
            "origin rebasing 后屏幕误差应 < 1e-3 像素，实际 {rebased_error:e}"
        );
        // 局部↔世界往返精度受 f32 限制但仍在亚毫米级（局部量级 ~0.2）
        let (back_x, back_y) = camera.local_to_world(local[0], local[1]);
        assert!((back_x - probe.0).abs() < 1e-6);
        assert!((back_y - probe.1).abs() < 1e-6);

        // 连续平移：每步 1 像素，屏幕位移应均匀无量化抖动，且平移足够远后自动 rebase
        let tracked = (center_x + 0.5, center_y + 0.25);
        let initial_origin = camera.origin();
        let mut previous_screen = {
            let local = camera.world_to_local(tracked.0, tracked.1);
            camera.local_to_screen(local[0], local[1])
        };
        let mut max_step_error = 0.0f64;
        let mut max_local_magnitude = 0.0f32;
        for _ in 0..2500 {
            camera.pan_by_pixels(1.0, 0.0).expect("平移");
            let local = camera.world_to_local(tracked.0, tracked.1);
            max_local_magnitude = max_local_magnitude.max(local[0].abs()).max(local[1].abs());
            let screen = camera.local_to_screen(local[0], local[1]);
            // 世界坐标精确值：屏幕也应移动 1 像素（拖动 +1 → 内容右移 +1）
            let exact = camera.world_to_screen(tracked.0, tracked.1);
            let step_error = (screen.0 - exact.0).hypot(screen.1 - exact.1);
            assert!(step_error < 1e-3, "局部渲染误差 {step_error:e} 像素");
            let delta_x = screen.0 - previous_screen.0;
            let delta_y = screen.1 - previous_screen.1;
            // 每步平移量为 1 像素（旋转 0.3 下屏幕 x 位移恰为 +1? 拖动 map right 1px → screen delta +1px）
            max_step_error = max_step_error.max((delta_x - 1.0).abs()).max(delta_y.abs());
            previous_screen = screen;
        }
        assert!(
            max_step_error < 1e-3,
            "连续平移步进误差应 < 1e-3 像素，实际 {max_step_error:e}"
        );
        assert_ne!(
            camera.origin(),
            initial_origin,
            "远距离平移后应触发 origin rebasing"
        );
        let threshold = camera.viewport_world_diagonal();
        assert!(
            f64::from(max_local_magnitude) <= threshold * 2.5,
            "局部坐标应保持有界（{max_local_magnitude} <= {}）",
            threshold * 2.5
        );
        // 显式 rebase 后原点等于中心
        camera.rebase_origin();
        assert_eq!(camera.origin(), camera.center());
        // 视口/缩放变化后阈值缩小也可触发 rebase
        let mut zoomed = configured_camera(center_x, center_y, 1600.0, 1200.0, 1.0, 0.0);
        zoomed.pan_by_pixels(1500.0, 0.0).expect("平移");
        // 移动 1500 地图单位 < 阈值 2000：未 rebase
        assert_eq!(zoomed.origin(), [center_x, center_y]);
        zoomed.set_scale(10.0).expect("放大");
        // 放大后阈值缩小为 200，漂移 1500 > 200 → 触发 rebase
        assert_eq!(zoomed.origin(), zoomed.center());
    }

    #[test]
    fn camera_scale_denominator_and_viewport_resize() {
        let mut camera = Camera::new(500_000.0, 4_000_000.0, 1000.0, 800.0).expect("相机");
        // 96 DPI、地图单位为米、比例尺 1:10,000 → 每像素 2.6458333 米
        camera
            .set_scale_denominator(10_000.0, 96.0, 1.0)
            .expect("设置比例尺");
        let expected_resolution = 10_000.0 * METERS_PER_INCH / 96.0;
        assert!(approx(camera.resolution(), expected_resolution, 1e-12));
        assert!(approx(
            camera.scale(),
            96.0 / (10_000.0 * METERS_PER_INCH),
            1e-12
        ));
        let denominator = camera.scale_denominator(96.0, 1.0).expect("读取比例尺");
        assert!(approx(denominator, 10_000.0, 1e-6));

        // 不同 DPI/单位换算：1 地图单位 = 1000 米
        let other_dpi = 144.0;
        let unit = 1000.0;
        camera
            .set_scale_denominator(50_000.0, other_dpi, unit)
            .expect("设置比例尺");
        let roundtrip = camera
            .scale_denominator(other_dpi, unit)
            .expect("读取比例尺");
        assert!(approx(roundtrip, 50_000.0, 1e-6));

        // 视口范围随缩放变化
        camera
            .set_scale_denominator(10_000.0, 96.0, 1.0)
            .expect("设置比例尺");
        let extent = camera.visible_extent().expect("范围");
        assert!(approx(extent.width(), 1000.0 * expected_resolution, 1e-6));
        assert!(approx(extent.height(), 800.0 * expected_resolution, 1e-6));
        assert!(approx(extent.center().x, 500_000.0, 1e-9));
        assert!(approx(extent.center().y, 4_000_000.0, 1e-9));

        // 视口尺寸变化：分辨率不变、范围按比例变化、中心不变
        camera.set_viewport(2000.0, 400.0).expect("视口变化");
        let resized = camera.visible_extent().expect("范围");
        assert!(approx(resized.width(), extent.width() * 2.0, 1e-6));
        assert!(approx(resized.height(), extent.height() * 0.5, 1e-6));
        assert_eq!(camera.center(), [500_000.0, 4_000_000.0]);
        assert_eq!(camera.viewport(), [2000.0, 400.0]);
        assert!(
            Camera::new(0.0, 0.0, 1.0, 1.0)
                .expect("相机")
                .scale_denominator(96.0, 1.0)
                .is_ok()
        );
    }
}
