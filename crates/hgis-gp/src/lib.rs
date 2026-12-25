//! L4 · 地理处理：ToolDef 注册表、参数系统、执行引擎、ModelBuilder。
//!
//! 分层规则：只允许依赖 L0–L3。
//!
//! 模块：
//! - [`registry`]：ToolDef DSL 与工具注册表（T2020）——声明式工具定义（分类、参数、输出、环境、
//!   验证器、执行器）、内置示例工具、统一校验与调用发现接口。

pub mod registry;

pub use registry::{
    CategoryId, EnvDef, EnvironmentKey, OutputDef, OutputKind, ParamDef, ParamType,
    ToolCallOptions, ToolCatalog, ToolCategory, ToolContext, ToolDef, ToolExecutor, ToolId,
    ToolInput, ToolMetadata, ToolOutputs, ToolProgress, ToolRegistry, ToolValidator, env, output,
    param, sample_tools,
};

/// 本 crate 在分层架构中的层级（L4）。
pub const LAYER: u8 = 4;

/// 直接依赖的层级（用于自检与文档）。
pub const DEPENDENCY_LAYERS: &[u8] = &[
    hgis_core::LAYER,
    hgis_geom::LAYER,
    hgis_data::LAYER,
    hgis_map::LAYER,
    hgis_analysis::LAYER,
];
