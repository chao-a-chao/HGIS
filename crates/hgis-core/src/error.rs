//! 统一错误类型与错误分类。

/// 错误类别（供 UI / GP 层统一处理与错误码展示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    Io,
    Input,
    Unsupported,
    Cancelled,
    Budget,
    Internal,
}

impl ErrorCategory {
    /// 稳定错误码（写入日志与结果记录）。
    pub const fn code(self) -> &'static str {
        match self {
            Self::Io => "E_IO",
            Self::Input => "E_INPUT",
            Self::Unsupported => "E_UNSUPPORTED",
            Self::Cancelled => "E_CANCELLED",
            Self::Budget => "E_BUDGET",
            Self::Internal => "E_INTERNAL",
        }
    }
}

/// HGIS 统一错误类型。
#[derive(Debug, thiserror::Error)]
pub enum HgisError {
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("无效输入: {0}")]
    InvalidInput(String),
    #[error("不支持: {0}")]
    Unsupported(String),
    #[error("操作已取消")]
    Cancelled,
    #[error("内存预算超限: 请求 {requested} 字节，已用 {used}/{limit}")]
    BudgetExceeded {
        requested: usize,
        used: usize,
        limit: usize,
    },
    #[error("内部错误: {0}")]
    Internal(String),
}

impl HgisError {
    /// 返回错误类别。
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Io(_) => ErrorCategory::Io,
            Self::InvalidInput(_) => ErrorCategory::Input,
            Self::Unsupported(_) => ErrorCategory::Unsupported,
            Self::Cancelled => ErrorCategory::Cancelled,
            Self::BudgetExceeded { .. } => ErrorCategory::Budget,
            Self::Internal(_) => ErrorCategory::Internal,
        }
    }

    /// 是否为取消错误。
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// 统一 `Result` 别名。
pub type Result<T> = std::result::Result<T, HgisError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_converts_and_maps_category() {
        let err: HgisError = std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
        assert_eq!(err.category(), ErrorCategory::Io);
        assert_eq!(err.category().code(), "E_IO");
        assert!(err.to_string().contains("I/O"));
    }

    #[test]
    fn cancelled_error_is_recognised() {
        let err = HgisError::Cancelled;
        assert!(err.is_cancelled());
        assert_eq!(err.category(), ErrorCategory::Cancelled);
    }

    #[test]
    fn budget_error_reports_numbers() {
        let err = HgisError::BudgetExceeded {
            requested: 10,
            used: 5,
            limit: 8,
        };
        assert_eq!(err.category(), ErrorCategory::Budget);
        let text = err.to_string();
        assert!(text.contains("10"));
        assert!(text.contains("5/8"));
    }
}
