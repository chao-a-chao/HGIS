//! 扫描进度回调。

use std::sync::Arc;

/// 扫描进度快照。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScanProgress {
    /// 已检查的源行数（含未匹配的行）。
    pub rows_scanned: u64,
    /// 已匹配过滤条件的行数。
    pub rows_matched: u64,
    /// 已产出的行数（受 limit 约束）。
    pub rows_emitted: u64,
    /// 已产出的批次数。
    pub batches_emitted: u64,
    /// 源数据总行数（未知时为 `None`）。
    pub total_rows: Option<u64>,
    /// 扫描是否已结束（正常结束、取消或出错）。
    pub finished: bool,
}

impl ScanProgress {
    /// 完成比例（`total_rows` 未知或为 0 时返回 `None`）。
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total_rows?;
        if total == 0 {
            return None;
        }
        Some((self.rows_emitted as f64 / total as f64).clamp(0.0, 1.0))
    }
}

/// 进度回调（线程安全、可克隆共享）。
pub type ProgressCallback = Arc<dyn Fn(&ScanProgress) + Send + Sync + 'static>;

/// 由闭包构造 [`ProgressCallback`]。
pub fn progress_callback<F>(callback: F) -> ProgressCallback
where
    F: Fn(&ScanProgress) + Send + Sync + 'static,
{
    Arc::new(callback)
}
