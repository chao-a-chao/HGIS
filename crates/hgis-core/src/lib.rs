//! L0 · 基础设施：错误、配置、日志、取消、内存预算、调度。
//!
//! 分层规则：本 crate 不得依赖任何上层 crate（见 `cargo xtask layering`）。

pub mod budget;
pub mod cancel;
pub mod config;
pub mod error;
pub mod logging;

pub use budget::{BudgetExceeded, MemoryBudget, MemoryPermit};
pub use cancel::CancellationToken;
pub use config::{Config, DEFAULT_MEMORY_BUDGET_BYTES, LogLevel};
pub use error::{ErrorCategory, HgisError, Result};

/// 本 crate 在分层架构中的层级（L0）。
pub const LAYER: u8 = 0;
