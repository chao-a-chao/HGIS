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

    // ------------------------------------------------------------------
    // 并发预留 / 释放、超限回调与 set_limit 的边界测试（Issue #11）
    // 全部使用 std::thread + Arc，不依赖随机数/时间，运行时间毫秒级。
    // ------------------------------------------------------------------

    /// 并发预留同一预算：任一时刻 `used() <= limit`，成功预留总量不超过上限，
    /// 全部 permit drop 后 `used() == 0` 且剩余额度恢复。
    #[test]
    fn budget_concurrent_try_reserve_never_exceeds_limit_and_recovers() {
        const THREADS: usize = 8;
        const LIMIT: usize = 1_000;
        const CHUNK: usize = 10;

        // 只对非动态调整上限的预算做精确快照断言：
        // limit 与 used 是两次独立读取，并发 set_limit 时无法构成一致快照。
        let budget = MemoryBudget::new(LIMIT);
        let observed_max = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for _ in 0..THREADS {
            let budget = budget.clone();
            let barrier = Arc::clone(&barrier);
            let observed_max = Arc::clone(&observed_max);
            handles.push(std::thread::spawn(move || {
                // 所有线程同时开始，放大竞争窗口。
                barrier.wait();
                let mut held: Vec<MemoryPermit> = Vec::new();
                for _ in 0..200 {
                    match budget.try_reserve(CHUNK) {
                        Ok(permit) => {
                            // 刚拿到许可时，已用量必须落在上限之内。
                            let used = budget.used();
                            assert!(used <= LIMIT, "used 超过上限");
                            observed_max.fetch_max(used, Ordering::SeqCst);
                            held.push(permit);
                        }
                        Err(HgisError::BudgetExceeded { .. }) => {
                            // 超限时已用量同样不能超过上限。
                            assert!(budget.used() <= LIMIT, "超限路径下 used 超过上限");
                        }
                        Err(other) => panic!("try_reserve 不应返回其他错误: {other:?}"),
                    }
                }
                held.len()
            }));
        }

        let granted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        // 任一时刻同时持有的额度不超过上限；permit 在线程结束时才释放，
        // 因此跨线程的累计成功次数可以超过 LIMIT / CHUNK。
        assert!(granted > 0, "至少应有一次预留成功");
        let observed_max = observed_max.load(Ordering::SeqCst);
        assert!(
            observed_max <= LIMIT,
            "观测到的最大已用量 {observed_max} 超过上限 {LIMIT}"
        );
        assert!(
            observed_max >= LIMIT,
            "竞争下应至少观测到一次用满上限，实际最大 {observed_max}"
        );
        assert!(budget.used() <= LIMIT);

        // 所有线程结束后所有 permit 都已 drop：额度完全归还。
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.remaining(), LIMIT);

        // 归还后可以重新预留满额。
        let _full = budget.try_reserve(LIMIT).expect("额度已完全恢复");
        assert_eq!(budget.remaining(), 0);
    }

    /// 交替预留/释放的并发压力：线程不断申请小块并立即释放，
    /// 任一时刻已用量不超过上限，结束后归零。
    #[test]
    fn budget_concurrent_reserve_and_release_stress() {
        const THREADS: usize = 8;
        const LIMIT: usize = 256;
        const ITERATIONS: usize = 500;

        let budget = MemoryBudget::new(LIMIT);
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for thread_index in 0..THREADS {
            let budget = budget.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                // 不同线程申请不同大小的块，让释放顺序与申请顺序交错。
                let size = 1 + thread_index * 3;
                let mut ok_count = 0usize;
                for i in 0..ITERATIONS {
                    if let Ok(permit) = budget.try_reserve(size) {
                        ok_count += 1;
                        assert_eq!(permit.bytes(), size);
                        assert!(budget.used() <= LIMIT);
                        // 隔几次才释放，模拟短生命周期许可的叠加。
                        if i % 3 == 0 {
                            drop(permit);
                        }
                        // 其余 permit 在本轮结束时 drop。
                    }
                }
                ok_count
            }));
        }

        let ok: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(ok > 0, "至少应有一次预留成功");
        assert_eq!(budget.used(), 0, "所有 permit drop 后 used 必须归零");
        assert_eq!(budget.remaining(), LIMIT);
    }

    /// 超限回调在多线程下被调用：次数与失败次数一致、无死锁/panic，
    /// 且回调拿到的 `BudgetExceeded` 字段自洽（requested > 剩余额度）。
    #[test]
    fn budget_concurrent_on_exceeded_callback_is_called_without_deadlock() {
        const THREADS: usize = 8;
        const LIMIT: usize = 100;
        const CHUNK: usize = 30;
        const ATTEMPTS_PER_THREAD: usize = 50;

        let budget = MemoryBudget::new(LIMIT);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_for_callback = Arc::clone(&hits);
        budget.on_exceeded(move |info| {
            // 回调里只做原子操作，不访问预算，避免任何潜在重入。
            assert!(info.requested > info.limit - info.used.min(info.limit));
            hits_for_callback.fetch_add(1, Ordering::SeqCst);
        });

        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let budget = budget.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut failures = 0usize;
                // 每个线程持有自己的 permit 列表，直到结束才释放，
                // 这样总需求远超上限，必然触发超限回调。
                let mut held = Vec::new();
                for _ in 0..ATTEMPTS_PER_THREAD {
                    match budget.try_reserve(CHUNK) {
                        Ok(permit) => held.push(permit),
                        Err(HgisError::BudgetExceeded {
                            requested,
                            used,
                            limit,
                        }) => {
                            failures += 1;
                            assert_eq!(requested, CHUNK);
                            assert!(used <= limit);
                            assert!(requested > limit - used, "超限判定必须成立");
                        }
                        Err(other) => panic!("try_reserve 不应返回其他错误: {other:?}"),
                    }
                }
                failures
            }));
        }

        let failures: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        // 8 线程 × 50 次 × 30 字节远大于 100 字节上限：必定有大量超限。
        assert!(failures > 0, "竞争下应至少触发一次超限");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            failures,
            "回调次数应等于 try_reserve 返回超限错误的次数"
        );
        assert!(budget.used() <= LIMIT);
        assert_eq!(budget.used(), 0, "线程结束释放全部 permit 后应归零");
    }

    /// 缩容：已预留量不变，剩余额度按新上限饱和计算，超额部分不可再预留；
    /// 扩容：剩余额度立即增加，可继续预留。
    #[test]
    fn budget_set_limit_shrink_and_grow_semantics() {
        let budget = MemoryBudget::new(100);
        let held = budget.try_reserve(60).expect("初始额度足够");
        assert_eq!(budget.remaining(), 40);

        // 缩容到 50（小于已用 60）：remaining 饱和为 0，任何新预留都失败。
        budget.set_limit(50);
        assert_eq!(budget.limit(), 50);
        assert_eq!(budget.used(), 60, "缩容不影响已预留量");
        assert_eq!(budget.remaining(), 0, "remaining 饱和到 0");
        assert!(
            budget.try_reserve(1).is_err(),
            "缩容到低于已用量后不可再预留"
        );

        // 扩容到 200：剩余 = 200 - 60 = 140。
        budget.set_limit(200);
        assert_eq!(budget.remaining(), 140);
        let extra = budget.try_reserve(140).expect("扩容后的剩余额度可用");
        assert_eq!(budget.used(), 200);
        assert_eq!(budget.remaining(), 0);
        assert!(budget.try_reserve(1).is_err());

        drop(extra);
        drop(held);
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.remaining(), 200);
    }

    /// 多线程下动态调整上限（缩容 / 扩容交替）：无论上限如何变化，
    /// 任一时刻已用量不超过当时的“有效上限”上限上界（取扩容后的最大值），
    /// 且结束时额度完全归还。
    #[test]
    fn budget_concurrent_set_limit_keeps_invariants() {
        const THREADS: usize = 8;
        const CHUNK: usize = 10;
        const MAX_LIMIT: usize = 500;

        let budget = MemoryBudget::new(200);
        let barrier = Arc::new(std::sync::Barrier::new(THREADS + 1));
        let mut handles = Vec::with_capacity(THREADS);

        // 工作线程：反复预留/释放，观察 used 不超过当前上限或历史最大上限。
        for _ in 0..THREADS {
            let budget = budget.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..300 {
                    if let Ok(permit) = budget.try_reserve(CHUNK) {
                        assert!(
                            budget.used() <= MAX_LIMIT,
                            "used 不得超过任何时刻的最大上限"
                        );
                        // 短暂持有后释放，制造与 set_limit 的交错。
                        std::thread::yield_now();
                        drop(permit);
                    }
                    // 缩容后 used 可能暂时大于 limit（已预留量不受影响），
                    // 但 remaining 必须饱和到 0 且不超过历史最大上限。
                    // limit 与 used 是两次独立读取，并发 set_limit 时
                    // remaining() 只能按单次调用自身的一致性来断言。
                    let remaining = budget.remaining();
                    assert!(
                        remaining <= MAX_LIMIT,
                        "remaining {remaining} 超过历史最大上限 {MAX_LIMIT}"
                    );
                    assert!(budget.used() <= MAX_LIMIT, "used 不得超过历史最大上限");
                }
            }));
        }

        // 调整线程：在 [CHUNK, MAX_LIMIT] 之间来回改上限。
        let budget_for_adjust = budget.clone();
        let barrier_adjust = Arc::clone(&barrier);
        let adjust = std::thread::spawn(move || {
            barrier_adjust.wait();
            for round in 0..100 {
                budget_for_adjust.set_limit(if round % 2 == 0 { CHUNK } else { MAX_LIMIT });
                std::thread::yield_now();
            }
            budget_for_adjust.set_limit(MAX_LIMIT);
        });

        for handle in handles {
            handle.join().unwrap();
        }
        adjust.join().unwrap();

        assert_eq!(budget.limit(), MAX_LIMIT);
        assert_eq!(budget.used(), 0, "所有 permit 释放后应归零");
        assert_eq!(budget.remaining(), MAX_LIMIT);
        // 最终上限下可以重新预留满额。
        let _full = budget.try_reserve(MAX_LIMIT).expect("最终额度应完全恢复");
    }

    /// 预算与许可可跨线程移动：在线程 A 预留，在线程 B 释放也能正确归还。
    #[test]
    fn budget_permit_can_be_released_on_another_thread() {
        let budget = MemoryBudget::new(64);
        let permit = budget.try_reserve(40).expect("额度足够");
        assert_eq!(budget.used(), 40);

        let budget_for_thread = budget.clone();
        let releaser = std::thread::spawn(move || {
            assert_eq!(budget_for_thread.used(), 40);
            drop(permit);
            assert_eq!(budget_for_thread.used(), 0);
            budget_for_thread.remaining()
        });
        let remaining = releaser.join().unwrap();
        assert_eq!(remaining, 64);
        assert_eq!(budget.used(), 0);
    }
}
