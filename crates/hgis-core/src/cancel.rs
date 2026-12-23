//! 取消令牌：线程安全、支持父子传播与取消回调。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::error::{HgisError, Result};

type CancelCallback = Box<dyn FnOnce() + Send + 'static>;

struct CancelState {
    cancelled: AtomicBool,
    children: Mutex<Vec<Weak<CancelState>>>,
    callbacks: Mutex<Vec<CancelCallback>>,
}

impl CancelState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(false),
            children: Mutex::new(Vec::new()),
            callbacks: Mutex::new(Vec::new()),
        })
    }

    fn cancel(self: &Arc<Self>) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        // 先执行本节点的回调，再向子节点传播。
        let callbacks: Vec<CancelCallback> = {
            let mut guard = self
                .callbacks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for callback in callbacks {
            callback();
        }
        let children: Vec<Arc<CancelState>> = {
            let guard = self.children.lock().unwrap_or_else(PoisonError::into_inner);
            guard.iter().filter_map(Weak::upgrade).collect()
        };
        for child in children {
            child.cancel();
        }
    }
}

/// 取消令牌（可克隆，克隆共享同一状态）。
#[derive(Clone)]
pub struct CancellationToken {
    state: Arc<CancelState>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancellationToken {
    /// 创建未取消的令牌。
    pub fn new() -> Self {
        Self {
            state: CancelState::new(),
        }
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    /// 取消，并触发回调、向子令牌传播（幂等）。
    pub fn cancel(&self) {
        self.state.cancel();
    }

    /// 已取消则返回 `Err(Cancelled)`。
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(HgisError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// 创建子令牌：父令牌取消时自动取消；父令牌已取消时立即取消。
    pub fn child(&self) -> Self {
        let child = Self::new();
        if self.is_cancelled() {
            child.cancel();
            return child;
        }
        let mut guard = self
            .state
            .children
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push(Arc::downgrade(&child.state));
        // 加锁期间父令牌可能已取消，补一次检查避免漏传播。
        if self.is_cancelled() {
            drop(guard);
            child.cancel();
        }
        child
    }

    /// 注册取消回调；若已取消则立即执行。
    pub fn on_cancel(&self, callback: impl FnOnce() + Send + 'static) {
        if self.is_cancelled() {
            callback();
            return;
        }
        let mut guard = self
            .state
            .callbacks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            drop(guard);
            callback();
            return;
        }
        guard.push(Box::new(callback));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn check_returns_cancelled_after_cancel() {
        let token = CancellationToken::new();
        assert!(token.check().is_ok());
        token.cancel();
        assert!(token.is_cancelled());
        assert!(matches!(token.check(), Err(HgisError::Cancelled)));
    }

    #[test]
    fn cancel_is_idempotent_and_runs_callback_once() {
        let token = CancellationToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        token.on_cancel(move || {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        token.cancel();
        token.cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn callback_registered_after_cancel_runs_immediately() {
        let token = CancellationToken::new();
        token.cancel();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        token.on_cancel(move || {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn parent_cancel_propagates_to_children() {
        let parent = CancellationToken::new();
        let child = parent.child();
        let grandchild = child.child();
        assert!(!grandchild.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
        assert!(grandchild.is_cancelled());
    }

    #[test]
    fn child_created_after_parent_cancel_is_cancelled() {
        let parent = CancellationToken::new();
        parent.cancel();
        let child = parent.child();
        assert!(child.is_cancelled());
    }

    #[test]
    fn cloned_tokens_share_state() {
        let token = CancellationToken::new();
        let clone = token.clone();
        clone.cancel();
        assert!(token.is_cancelled());
    }
}
