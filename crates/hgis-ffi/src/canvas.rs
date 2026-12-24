//! 画布桥接（T0030）：把 `hgis-render` 的 wgpu 画布暴露给 Swift（NSView / CAMetalLayer）。

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use hgis_render::canvas::{CanvasRenderer, SurfaceInfo, physical_size};
use hgis_render::stats::FrameStats;

use crate::FfiError;

/// 画布表面信息（Swift 侧调试/状态显示用）。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CanvasInfo {
    /// 适配器名称。
    pub adapter: String,
    /// 后端名称（macOS 为 `Metal`）。
    pub backend: String,
    /// 表面纹理格式（优先 sRGB）。
    pub format: String,
    /// 呈现模式。
    pub present_mode: String,
    /// Alpha 合成模式。
    pub alpha_mode: String,
    /// 表面物理宽度（像素）。
    pub width: u32,
    /// 表面物理高度（像素）。
    pub height: u32,
    /// 当前 DPI 缩放因子。
    pub scale_factor: f64,
    /// 设备最大 2D 纹理边长。
    pub max_texture_dimension_2d: u32,
}

impl From<SurfaceInfo> for CanvasInfo {
    fn from(value: SurfaceInfo) -> Self {
        Self {
            adapter: value.adapter_name,
            backend: value.backend,
            format: value.format,
            present_mode: value.present_mode,
            alpha_mode: value.alpha_mode,
            width: value.width,
            height: value.height,
            scale_factor: value.scale_factor,
            max_texture_dimension_2d: value.max_texture_dimension_2d,
        }
    }
}

/// 画布帧率与呈现统计。
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct CanvasFrameStats {
    /// 帧序号（从 1 开始）。
    pub frame_index: u64,
    /// 本帧 CPU 提交耗时（毫秒）。
    pub frame_time_ms: f64,
    /// 与上一帧起始的间隔（毫秒）。
    pub frame_interval_ms: f64,
    /// 瞬时 FPS。
    pub instant_fps: f64,
    /// 滚动窗口平均 FPS。
    pub average_fps: f64,
    /// 窗口内最小 FPS。
    pub min_fps: f64,
    /// 窗口内最大 FPS。
    pub max_fps: f64,
    /// 成功呈现帧数。
    pub frames_presented: u64,
    /// 表面过期/丢失次数。
    pub surface_outdated: u64,
    /// 表面重新配置次数。
    pub size_reconfigures: u64,
    /// 当前表面物理宽度（像素）。
    pub width: u32,
    /// 当前表面物理高度（像素）。
    pub height: u32,
    /// 当前 DPI 缩放因子。
    pub scale_factor: f64,
}

impl From<FrameStats> for CanvasFrameStats {
    fn from(value: FrameStats) -> Self {
        Self {
            frame_index: value.frame_index,
            frame_time_ms: value.frame_time_ms,
            frame_interval_ms: value.frame_interval_ms,
            instant_fps: value.instant_fps,
            average_fps: value.average_fps,
            min_fps: value.min_fps,
            max_fps: value.max_fps,
            frames_presented: value.frames_presented,
            surface_outdated: value.surface_outdated,
            size_reconfigures: value.size_reconfigures,
            width: value.width,
            height: value.height,
            scale_factor: value.scale_factor,
        }
    }
}

/// 物理像素尺寸（Swift 侧无需重复实现 DPI 换算）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct CanvasSize {
    /// 物理宽度（像素）。
    pub width: u32,
    /// 物理高度（像素）。
    pub height: u32,
}

/// 计算视图点尺寸在给定 DPI 缩放因子下的物理像素尺寸（Retina 清晰度换算）。
#[uniffi::export]
pub fn canvas_physical_size(
    width_points: f64,
    height_points: f64,
    scale_factor: f64,
) -> Result<CanvasSize, FfiError> {
    let (width, height) = physical_size(width_points, height_points, scale_factor)?;
    Ok(CanvasSize { width, height })
}

/// wgpu 画布对象：由 Swift 传入 `CAMetalLayer` 指针创建，渲染在 Rust/GPU 侧完成。
///
/// 方法可在任意线程调用（内部互斥保护）；Swift 侧在主线程显示链接回调中调用 `render_frame`。
#[derive(uniffi::Object)]
pub struct RenderCanvas {
    inner: Mutex<CanvasRenderer>,
}

#[uniffi::export]
impl RenderCanvas {
    /// 由 `CAMetalLayer` 裸指针初始化 wgpu 画布（设备、队列与表面配置）。
    ///
    /// `layer_handle` 为 `Unmanaged.passUnretained(layer).toOpaque()` 的整数值，必须指向
    /// 生命周期覆盖画布对象的 `CAMetalLayer`；宽高为视图点尺寸，`scale_factor` 为 Retina 缩放因子。
    #[uniffi::constructor]
    pub fn new(
        layer_handle: u64,
        width_points: f64,
        height_points: f64,
        scale_factor: f64,
    ) -> Result<Arc<Self>, FfiError> {
        if layer_handle == 0 {
            return Err(FfiError::InvalidInput("CAMetalLayer 句柄为空".to_string()));
        }
        let layer = layer_handle as usize as *mut c_void;
        // 安全性由调用方保证：句柄来自存活的 CAMetalLayer（Swift 侧视图持有该层）。
        let renderer =
            unsafe { CanvasRenderer::new(layer, width_points, height_points, scale_factor) }?;
        Ok(Arc::new(Self {
            inner: Mutex::new(renderer),
        }))
    }

    /// 更新视图尺寸与 DPI（窗口缩放/屏幕切换），物理尺寸变化时重新配置表面。
    pub fn resize(
        &self,
        width_points: f64,
        height_points: f64,
        scale_factor: f64,
    ) -> Result<CanvasInfo, FfiError> {
        let mut guard = self.lock()?;
        Ok(guard
            .resize(width_points, height_points, scale_factor)?
            .into())
    }

    /// 设置清屏颜色（RGBA，各分量 0..=1）。
    pub fn set_clear_color(&self, r: f64, g: f64, b: f64, a: f64) -> Result<(), FfiError> {
        let mut guard = self.lock()?;
        guard.set_clear_color(r, g, b, a)?;
        Ok(())
    }

    /// 渲染并呈现一帧（清屏），返回本帧统计。
    pub fn render_frame(&self) -> Result<CanvasFrameStats, FfiError> {
        let mut guard = self.lock()?;
        Ok(guard.render_frame()?.into())
    }

    /// 表面/设备信息。
    pub fn info(&self) -> Result<CanvasInfo, FfiError> {
        let guard = self.lock()?;
        Ok(guard.surface_info().into())
    }

    /// 最近一次渲染的帧统计（尚未渲染时为零值统计，尺寸/缩放为当前值）。
    pub fn stats(&self) -> Result<CanvasFrameStats, FfiError> {
        let guard = self.lock()?;
        Ok(guard.stats().into())
    }
}

impl RenderCanvas {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, CanvasRenderer>, FfiError> {
        self.inner
            .lock()
            .map_err(|_| FfiError::Internal("画布状态锁已损坏".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_bridge_physical_size_record() {
        let size = canvas_physical_size(800.0, 600.0, 2.0).expect("Retina 尺寸");
        assert_eq!(
            size,
            CanvasSize {
                width: 1600,
                height: 1200
            }
        );
        assert!(matches!(
            canvas_physical_size(1.0, 1.0, 0.0),
            Err(FfiError::InvalidInput(_))
        ));
    }

    #[test]
    fn canvas_bridge_rejects_null_layer_handle() {
        assert!(matches!(
            RenderCanvas::new(0, 100.0, 100.0, 1.0),
            Err(FfiError::InvalidInput(_))
        ));
    }
}
