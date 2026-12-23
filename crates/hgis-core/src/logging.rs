//! 日志初始化（基于 `tracing`）。

use tracing_subscriber::EnvFilter;

use crate::config::LogLevel;

/// 初始化日志；重复调用安全（仅首次生效）。返回是否由本次调用完成初始化。
///
/// 过滤级别优先取环境变量 `HGIS_LOG`，否则使用 `level`。
pub fn init_logging(level: LogLevel) -> bool {
    let filter =
        EnvFilter::try_from_env("HGIS_LOG").unwrap_or_else(|_| EnvFilter::new(level.as_filter()));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_logging_is_idempotent() {
        // 第一次可能成功也可能已被其他测试初始化；关键是重复调用不 panic。
        let _ = init_logging(LogLevel::Debug);
        let second = init_logging(LogLevel::Debug);
        assert!(!second);
    }
}
