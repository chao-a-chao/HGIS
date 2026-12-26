//! T0060 百万要素基准场景：合成点/面数据集生成器、帧率/内存测量与可复现报告。
//!
//! 口径见 `docs/31-百万要素基准场景口径.md`：
//! - [`synth`]：确定性（固定种子）百万点/面合成数据集生成与 CSV/NDJSON 写出；
//! - [`scenario`]：用 LOD 管理器在 1080p 下模拟平移/缩放帧，采集逐帧耗时；
//! - [`report`]：结构化 JSON + Markdown 报告（固定配置、种子、校验和与判定阈值）；
//! - [`memory`]：跨平台读取进程常驻内存（RSS）与 CPU 型号（用于报告环境信息）。
//!
//! T0061 500MB GeoPackage 打开基准口径见 `docs/36-GeoPackage打开基准口径.md`：
//! - [`gpkg`]：确定性 500MB GeoPackage 合成、打开/首屏/属性分页耗时与 UI 心跳测量。

pub mod gpkg;
pub mod memory;
pub mod report;
pub mod scenario;
pub mod synth;

use std::fmt;
use std::io;
use std::path::PathBuf;

pub use report::{
    DatasetSummary, EnvironmentReport, FrameStats, LodSummary, MemoryReport, P0Report, PhaseReport,
    RenderReport, ScenarioSummary,
};
pub use scenario::{ScenarioConfig, run_p0};
pub use synth::{SynthConfig, SynthDataset, SynthManifest};

/// 基准工具错误。
#[derive(Debug)]
pub enum BenchError {
    /// 配置或命令行参数非法。
    Config(String),
    /// 文件读写失败。
    Io {
        /// 失败路径。
        path: PathBuf,
        /// 底层错误。
        source: io::Error,
    },
    /// 渲染/引擎错误。
    Engine(String),
    /// 数据层（GeoPackage 读写/扫描）错误。
    Data(String),
    /// GPU 初始化失败。
    Gpu(String),
}

impl fmt::Display for BenchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "配置错误：{message}"),
            Self::Io { path, source } => write!(f, "读写 {} 失败：{source}", path.display()),
            Self::Engine(message) => write!(f, "引擎错误：{message}"),
            Self::Data(message) => write!(f, "数据错误：{message}"),
            Self::Gpu(message) => write!(f, "GPU 错误：{message}"),
        }
    }
}

impl std::error::Error for BenchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<hgis_core::HgisError> for BenchError {
    fn from(error: hgis_core::HgisError) -> Self {
        Self::Engine(error.to_string())
    }
}

/// 基准工具结果别名。
pub type BenchResult<T> = Result<T, BenchError>;
