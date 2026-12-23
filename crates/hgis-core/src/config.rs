//! 全局配置。

use std::path::PathBuf;

use crate::budget::MemoryBudget;

/// 日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    /// 转为 `tracing` 过滤指令。
    pub const fn as_filter(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// 解析（大小写不敏感）。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }
}

/// 默认内存预算：1 GiB。
pub const DEFAULT_MEMORY_BUDGET_BYTES: usize = 1024 * 1024 * 1024;

/// 应用/引擎配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// 内存预算（字节）。
    pub memory_budget_bytes: usize,
    /// 临时工作空间目录（GP 溢出、缓存等）；`None` 时使用系统临时目录。
    pub scratch_dir: Option<PathBuf>,
    /// 日志级别。
    pub log_level: LogLevel,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            memory_budget_bytes: DEFAULT_MEMORY_BUDGET_BYTES,
            scratch_dir: None,
            log_level: LogLevel::Info,
        }
    }
}

impl Config {
    /// 设置内存预算。
    pub fn with_memory_budget(mut self, bytes: usize) -> Self {
        self.memory_budget_bytes = bytes;
        self
    }

    /// 设置临时目录。
    pub fn with_scratch_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.scratch_dir = Some(dir.into());
        self
    }

    /// 设置日志级别。
    pub fn with_log_level(mut self, level: LogLevel) -> Self {
        self.log_level = level;
        self
    }

    /// 按配置创建内存预算。
    pub fn memory_budget(&self) -> MemoryBudget {
        MemoryBudget::new(self.memory_budget_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sensible() {
        let config = Config::default();
        assert_eq!(config.memory_budget_bytes, DEFAULT_MEMORY_BUDGET_BYTES);
        assert!(config.scratch_dir.is_none());
        assert_eq!(config.log_level, LogLevel::Info);
    }

    #[test]
    fn builders_override_fields() {
        let config = Config::default()
            .with_memory_budget(64 * 1024 * 1024)
            .with_scratch_dir("/tmp/hgis")
            .with_log_level(LogLevel::Debug);
        assert_eq!(config.memory_budget_bytes, 64 * 1024 * 1024);
        assert_eq!(
            config.scratch_dir.as_deref(),
            Some(std::path::Path::new("/tmp/hgis"))
        );
        assert_eq!(config.log_level, LogLevel::Debug);
    }

    #[test]
    fn log_level_parses() {
        assert_eq!(LogLevel::parse("WARN"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("warning"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("trace"), Some(LogLevel::Trace));
        assert_eq!(LogLevel::parse("nope"), None);
    }

    #[test]
    fn memory_budget_uses_configured_limit() {
        let budget = Config::default().with_memory_budget(123).memory_budget();
        assert_eq!(budget.limit(), 123);
    }
}
