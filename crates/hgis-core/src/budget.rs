//! 内存预算计量器：按字节预留、归还，超限时返回错误并触发回调。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::{HgisError, Result};

/// 超限信息（传给回调）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetExceeded {
    pub requested: usize,
    pub used: usize,
    pub limit: usize,
}

type ExceededCallback = Arc<dyn Fn(&BudgetExceeded) + Send + Sync + 'static>;

struct BudgetInner {
    limit: AtomicUsize,
    used: AtomicUsize,
    callback: Mutex<Option<ExceededCallback>>,
}

/// 内存预算（可克隆，克隆共享同一预算）。
#[derive(Clone)]
pub struct MemoryBudget {
    inner: Arc<BudgetInner>,
}

impl std::fmt::Debug for MemoryBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryBudget")
            .field("limit", &self.limit())
            .field("used", &self.used())
            .finish()
    }
}

impl MemoryBudget {
    /// 创建预算（字节）。
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            inner: Arc::new(BudgetInner {
                limit: AtomicUsize::new(limit_bytes),
                used: AtomicUsize::new(0),
                callback: Mutex::new(None),
            }),
        }
    }

    /// 当前上限（字节）。
    pub fn limit(&self) -> usize {
        self.inner.limit.load(Ordering::SeqCst)
    }

    /// 调整上限（不影响已预留的量）。
    pub fn set_limit(&self, limit_bytes: usize) {
        self.inner.limit.store(limit_bytes, Ordering::SeqCst);
    }

    /// 已预留（字节）。
    pub fn used(&self) -> usize {
        self.inner.used.load(Ordering::SeqCst)
    }

    /// 剩余（字节，饱和到 0）。
    pub fn remaining(&self) -> usize {
        self.limit().saturating_sub(self.used())
    }

    /// 注册超限回调（覆盖之前的回调）。
    pub fn on_exceeded(&self, callback: impl Fn(&BudgetExceeded) + Send + Sync + 'static) {
        let mut guard = self
            .inner
            .callback
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(Arc::new(callback));
    }

    /// 尝试预留 `bytes` 字节；成功返回 RAII 许可，释放时自动归还。
    pub fn try_reserve(&self, bytes: usize) -> Result<MemoryPermit> {
        let limit = self.limit();
        loop {
            let used = self.used();
            let Some(new_used) = used.checked_add(bytes) else {
                self.notify_exceeded(BudgetExceeded {
                    requested: bytes,
                    used,
                    limit,
                });
                return Err(HgisError::BudgetExceeded {
                    requested: bytes,
                    used,
                    limit,
                });
            };
            if new_used > limit {
                self.notify_exceeded(BudgetExceeded {
                    requested: bytes,
                    used,
                    limit,
                });
                return Err(HgisError::BudgetExceeded {
                    requested: bytes,
                    used,
                    limit,
                });
            }
            if self
                .inner
                .used
                .compare_exchange(used, new_used, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(MemoryPermit {
                    budget: self.clone(),
                    bytes,
                });
            }
        }
    }

    fn notify_exceeded(&self, info: BudgetExceeded) {
        let callback = self
            .inner
            .callback
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(callback) = callback {
            callback(&info);
        }
    }

    fn release(&self, bytes: usize) {
        // 预留与归还应严格配对；使用 fetch_sub 避免溢出时 panic。
        let previous = self.inner.used.fetch_sub(bytes, Ordering::SeqCst);
        debug_assert!(previous >= bytes, "MemoryBudget 释放量大于已预留量");
        if previous < bytes {
            self.inner.used.store(0, Ordering::SeqCst);
        }
    }
}

/// 内存预留许可；`Drop` 时归还预算。
#[derive(Debug)]
pub struct MemoryPermit {
    budget: MemoryBudget,
    bytes: usize,
}

impl MemoryPermit {
    /// 本次预留的字节数。
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// 所属预算。
    pub fn budget(&self) -> &MemoryBudget {
        &self.budget
    }
}

impl Drop for MemoryPermit {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn reserve_and_release() {
        let budget = MemoryBudget::new(100);
        assert_eq!(budget.remaining(), 100);
        let permit = budget.try_reserve(60).expect("within budget");
        assert_eq!(budget.used(), 60);
        assert_eq!(budget.remaining(), 40);
        assert_eq!(permit.bytes(), 60);
        drop(permit);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn over_limit_returns_error_and_calls_backend() {
        let budget = MemoryBudget::new(100);
        let _held = budget.try_reserve(80).expect("within budget");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        budget.on_exceeded(move |_| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        let err = budget.try_reserve(30).expect_err("should exceed");
        assert!(matches!(
            err,
            HgisError::BudgetExceeded {
                requested: 30,
                used: 80,
                limit: 100
            }
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(budget.used(), 80);
    }

    #[test]
    fn exact_limit_is_allowed() {
        let budget = MemoryBudget::new(100);
        let _permit = budget.try_reserve(100).expect("exact limit allowed");
        assert!(budget.try_reserve(1).is_err());
    }

    #[test]
    fn set_limit_affects_future_reservations() {
        let budget = MemoryBudget::new(100);
        let _held = budget.try_reserve(50).unwrap();
        budget.set_limit(60);
        assert_eq!(budget.remaining(), 10);
        assert!(budget.try_reserve(11).is_err());
        assert!(budget.try_reserve(10).is_ok());
    }

    #[test]
    fn concurrent_reservations_never_exceed_limit() {
        let budget = MemoryBudget::new(1000);
        let mut handles = Vec::new();
        for _ in 0..8 {
            let budget = budget.clone();
            handles.push(std::thread::spawn(move || {
                let mut held = Vec::new();
                for _ in 0..200 {
                    if let Ok(permit) = budget.try_reserve(10) {
                        held.push(permit);
                    }
                    assert!(budget.used() <= 1000);
                }
                held.len()
            }));
        }
        let total: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(total > 0);
        assert!(budget.used() <= 1000);
    }
}
