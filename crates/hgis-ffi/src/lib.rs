//! L6 · 桥接层：UniFFI 导出（Swift 绑定）、命令总线适配、事件流。
//!
//! 分层规则：只允许依赖 L0–L5；不做业务逻辑。
//!
//! T0004 提供最小可用的桥接面：`hello`（同步）、`ping`（异步）、`fail`（错误映射）
//! 以及 `Bridge` 对象；后续 T0041/T0043 在此接入命令总线与事件流。

use std::sync::Arc;
use std::time::Duration;

uniffi::setup_scaffolding!();

mod canvas;
mod engine;
pub use canvas::{
    CanvasFrameStats, CanvasHud, CanvasInfo, CanvasSize, RenderCanvas, RenderModeDto,
    canvas_physical_size,
};
pub use engine::{
    CommandInfoDto, CommandResultDto, Engine, EngineEventDto, EngineEventListener, HistoryDto,
    HistoryResultDto, LayerDto, LayerSelectionDto, ProjectDto, SelectionDto, ViewDto,
};

/// 暴露给 Swift 的错误类型（由 `hgis_core::HgisError` 映射而来）。
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("无效输入: {0}")]
    InvalidInput(String),
    #[error("不支持: {0}")]
    Unsupported(String),
    #[error("操作已取消")]
    Cancelled,
    #[error("内部错误: {0}")]
    Internal(String),
}

impl From<hgis_core::HgisError> for FfiError {
    fn from(value: hgis_core::HgisError) -> Self {
        use hgis_core::HgisError;
        match value {
            HgisError::InvalidInput(message) => Self::InvalidInput(message),
            HgisError::Unsupported(message) => Self::Unsupported(message),
            HgisError::Cancelled => Self::Cancelled,
            other => Self::Internal(other.to_string()),
        }
    }
}

/// 异步 `ping` 的返回信息。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PingInfo {
    pub name: String,
    pub version: String,
    /// 引擎层层级（L5），用于验证 Rust 侧依赖链接正确。
    pub layer: u8,
    pub delayed_ms: u64,
}

/// 同步调用示例。
#[uniffi::export]
pub fn hello(name: String) -> String {
    format!(
        "Hello, {name} — HGIS {} (engine L{})",
        env!("CARGO_PKG_VERSION"),
        hgis_engine::LAYER
    )
}

/// 异步调用示例：可延迟返回，用于验证 Swift async/await 桥接。
#[uniffi::export(async_runtime = "tokio")]
pub async fn ping(delay_ms: u64) -> Result<PingInfo, FfiError> {
    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    Ok(PingInfo {
        name: "HGIS".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        layer: hgis_engine::LAYER,
        delayed_ms: delay_ms,
    })
}

/// 错误映射示例：按 `kind` 返回不同类型的错误，供 Swift 侧验证 `Error` 映射。
#[uniffi::export(async_runtime = "tokio")]
pub async fn fail(kind: String) -> Result<(), FfiError> {
    match kind.as_str() {
        "input" => Err(FfiError::InvalidInput("示例：参数不合法".to_string())),
        "unsupported" => Err(FfiError::Unsupported("示例：暂不支持该格式".to_string())),
        "cancelled" => Err(FfiError::Cancelled),
        other => Err(FfiError::Internal(format!("未知错误类型: {other}"))),
    }
}

/// 可持有状态的桥接对象（后续承载 Session / 命令总线）。
#[derive(uniffi::Object)]
pub struct Bridge;

#[uniffi::export(async_runtime = "tokio")]
impl Bridge {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    pub fn hello(&self, name: String) -> String {
        hello(name)
    }

    pub async fn ping(&self, delay_ms: u64) -> Result<PingInfo, FfiError> {
        ping(delay_ms).await
    }

    pub async fn fail(&self, kind: String) -> Result<(), FfiError> {
        fail(kind).await
    }
}

/// 本 crate 在分层架构中的层级（L6）。
pub const LAYER: u8 = 6;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
    hgis_render::LAYER,
    hgis_engine::LAYER,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_mentions_name_and_version() {
        let text = hello("Swift".to_string());
        assert!(text.contains("Swift"));
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
    }

    #[tokio::test]
    async fn ping_returns_engine_info() {
        let info = ping(0).await.expect("ping should succeed");
        assert_eq!(info.name, "HGIS");
        assert_eq!(info.layer, hgis_engine::LAYER);
        assert_eq!(info.delayed_ms, 0);
    }

    #[tokio::test]
    async fn fail_maps_each_kind() {
        assert!(matches!(
            fail("input".to_string()).await,
            Err(FfiError::InvalidInput(_))
        ));
        assert!(matches!(
            fail("unsupported".to_string()).await,
            Err(FfiError::Unsupported(_))
        ));
        assert!(matches!(
            fail("cancelled".to_string()).await,
            Err(FfiError::Cancelled)
        ));
        assert!(matches!(
            fail("other".to_string()).await,
            Err(FfiError::Internal(_))
        ));
    }

    #[test]
    fn core_error_converts_to_ffi_error() {
        let cancelled: FfiError = hgis_core::HgisError::Cancelled.into();
        assert!(matches!(cancelled, FfiError::Cancelled));

        let invalid: FfiError = hgis_core::HgisError::InvalidInput("x".to_string()).into();
        assert!(matches!(invalid, FfiError::InvalidInput(message) if message == "x"));

        let converted: FfiError = hgis_core::HgisError::from(std::io::Error::other("boom")).into();
        assert!(matches!(converted, FfiError::Internal(_)));
    }
}
