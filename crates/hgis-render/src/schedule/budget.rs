//! 帧预算与超预算降级：限制单帧 CPU 提交耗时、资源上传数、后台请求数与 draw call 数；
//! 连续超预算时逐级降级（减少预取 → 降低 LOD → 跳过标注），恢复后逐级回升。

use hgis_core::{HgisError, Result};

use crate::schedule::DEFAULT_CPU_BUDGET_MS;
use crate::schedule::DEFAULT_TARGET_FRAME_MS;

/// 帧预算配置（单帧上限）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameBudget {
    /// 目标帧间隔（毫秒；60fps 约 16.67ms）。
    pub target_frame_ms: f64,
    /// CPU 提交预算（毫秒；场景编译/上传编码/绘制编码，须 ≤ 目标帧间隔）。
    pub cpu_budget_ms: f64,
    /// 单帧最多上传/解码的资源数（瓦片/纹理/字形批次）。
    pub max_uploads_per_frame: usize,
    /// 单帧最多提交的后台预取/构建请求数。
    pub max_requests_per_frame: usize,
    /// 单帧 draw call 上限（超出视为超预算并触发降级）。
    pub max_draw_calls: u32,
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self {
            target_frame_ms: DEFAULT_TARGET_FRAME_MS,
            cpu_budget_ms: DEFAULT_CPU_BUDGET_MS,
            max_uploads_per_frame: 4,
            max_requests_per_frame: 16,
            max_draw_calls: 2048,
        }
    }
}

impl FrameBudget {
    /// 默认帧预算（60fps 目标、CPU 8ms、上传 4、请求 16、draw call 2048）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 校验预算参数（有限、正数、CPU 预算不超过目标帧间隔）。
    pub fn validate(&self) -> Result<()> {
        if !self.target_frame_ms.is_finite() || self.target_frame_ms <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "目标帧间隔必须有限且 > 0，实际 {}",
                self.target_frame_ms
            )));
        }
        if !self.cpu_budget_ms.is_finite() || self.cpu_budget_ms <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "CPU 帧预算必须有限且 > 0，实际 {}",
                self.cpu_budget_ms
            )));
        }
        if self.cpu_budget_ms > self.target_frame_ms {
            return Err(HgisError::InvalidInput(format!(
                "CPU 帧预算 {} ms 不能超过目标帧间隔 {} ms",
                self.cpu_budget_ms, self.target_frame_ms
            )));
        }
        if self.max_uploads_per_frame == 0 {
            return Err(HgisError::InvalidInput("每帧上传预算必须 ≥ 1".to_string()));
        }
        if self.max_requests_per_frame == 0 {
            return Err(HgisError::InvalidInput("每帧请求预算必须 ≥ 1".to_string()));
        }
        if self.max_draw_calls == 0 {
            return Err(HgisError::InvalidInput(
                "每帧 draw call 预算必须 ≥ 1".to_string(),
            ));
        }
        Ok(())
    }

    /// 设置目标帧间隔（毫秒）。
    pub fn with_target_frame_ms(mut self, ms: f64) -> Self {
        self.target_frame_ms = ms;
        self
    }

    /// 设置 CPU 提交预算（毫秒）。
    pub fn with_cpu_budget_ms(mut self, ms: f64) -> Self {
        self.cpu_budget_ms = ms;
        self
    }

    /// 设置每帧上传预算。
    pub fn with_max_uploads_per_frame(mut self, count: usize) -> Self {
        self.max_uploads_per_frame = count;
        self
    }

    /// 设置每帧后台请求预算。
    pub fn with_max_requests_per_frame(mut self, count: usize) -> Self {
        self.max_requests_per_frame = count;
        self
    }

    /// 设置每帧 draw call 上限。
    pub fn with_max_draw_calls(mut self, count: u32) -> Self {
        self.max_draw_calls = count;
        self
    }
}

/// 超预算降级动作（逐级加重）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DegradeAction {
    /// 正常：不降级。
    #[default]
    None,
    /// 减少预取：停止新预取，只保留视口内请求。
    ReducePrefetch,
    /// 降低 LOD：用更粗层级/更少瓦片，优先保证帧率。
    LowerLod,
    /// 跳过标注：最高级降级，暂不绘制文字/标注。
    SkipLabels,
}

impl DegradeAction {
    /// 中文标签（HUD/日志用）。
    pub const fn label(self) -> &'static str {
        match self {
            DegradeAction::None => "正常",
            DegradeAction::ReducePrefetch => "减少预取",
            DegradeAction::LowerLod => "降低 LOD",
            DegradeAction::SkipLabels => "跳过标注",
        }
    }

    /// 是否处于降级状态。
    pub const fn is_degraded(self) -> bool {
        !matches!(self, DegradeAction::None)
    }

    /// 下一级（到 [`DegradeAction::SkipLabels`] 后饱和）。
    pub const fn next(self) -> Self {
        match self {
            DegradeAction::None => DegradeAction::ReducePrefetch,
            DegradeAction::ReducePrefetch => DegradeAction::LowerLod,
            DegradeAction::LowerLod | DegradeAction::SkipLabels => DegradeAction::SkipLabels,
        }
    }

    /// 上一级（到 [`DegradeAction::None`] 后饱和）。
    pub const fn previous(self) -> Self {
        match self {
            DegradeAction::None | DegradeAction::ReducePrefetch => DegradeAction::None,
            DegradeAction::LowerLod => DegradeAction::ReducePrefetch,
            DegradeAction::SkipLabels => DegradeAction::LowerLod,
        }
    }

    /// 是否应停止/减少预取（[`ReducePrefetch`](Self::ReducePrefetch) 及以上）。
    pub const fn skip_prefetch(self) -> bool {
        self as u8 >= DegradeAction::ReducePrefetch as u8
    }

    /// 是否应降低 LOD（[`LowerLod`](Self::LowerLod) 及以上）。
    pub const fn lower_lod(self) -> bool {
        self as u8 >= DegradeAction::LowerLod as u8
    }

    /// 是否应跳过标注（[`SkipLabels`](Self::SkipLabels)）。
    pub const fn skip_labels(self) -> bool {
        matches!(self, DegradeAction::SkipLabels)
    }
}

/// 单帧预算消耗状态（每帧 [`begin`](Self::begin) 重置）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameBudgetState {
    uploads: usize,
    requests: usize,
    draw_calls: u32,
    cpu_ms: f64,
}

impl FrameBudgetState {
    /// 新建空的消耗状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 开始新的一帧：全部计数清零。
    pub fn begin(&mut self) {
        *self = Self::default();
    }

    /// 本帧已消耗的上传数。
    pub fn uploads(&self) -> usize {
        self.uploads
    }

    /// 本帧已消耗的后台请求数。
    pub fn requests(&self) -> usize {
        self.requests
    }

    /// 本帧已记录的 draw call 数。
    pub fn draw_calls(&self) -> u32 {
        self.draw_calls
    }

    /// 本帧已记录的 CPU 耗时（毫秒）。
    pub fn cpu_ms(&self) -> f64 {
        self.cpu_ms
    }

    /// 剩余上传额度。
    pub fn remaining_uploads(&self, budget: &FrameBudget) -> usize {
        budget.max_uploads_per_frame.saturating_sub(self.uploads)
    }

    /// 剩余后台请求额度。
    pub fn remaining_requests(&self, budget: &FrameBudget) -> usize {
        budget.max_requests_per_frame.saturating_sub(self.requests)
    }

    /// 尝试消耗一次上传额度；额度用尽返回 `false`。
    pub fn try_upload(&mut self, budget: &FrameBudget) -> bool {
        if self.uploads < budget.max_uploads_per_frame {
            self.uploads += 1;
            true
        } else {
            false
        }
    }

    /// 尝试消耗 `count` 次后台请求额度（不足则全部不消耗并返回 `false`）。
    pub fn try_requests(&mut self, budget: &FrameBudget, count: usize) -> bool {
        if count == 0 {
            return true;
        }
        if self.requests.saturating_add(count) <= budget.max_requests_per_frame {
            self.requests += count;
            true
        } else {
            false
        }
    }

    /// 记录本帧实际上传数（覆盖式，不受预算限制；用于帧结束报告真实消耗）。
    pub fn record_uploads(&mut self, uploads: usize) {
        self.uploads = uploads;
    }

    /// 记录本帧实际后台请求数（覆盖式，不受预算限制；用于帧结束报告真实消耗）。
    pub fn record_requests(&mut self, requests: usize) {
        self.requests = requests;
    }

    /// 记录本帧 draw call 数（覆盖式）。
    pub fn record_draw_calls(&mut self, draw_calls: u32) {
        self.draw_calls = draw_calls;
    }

    /// 记录本帧 CPU 耗时（毫秒；负数/非有限忽略）。
    pub fn record_cpu_ms(&mut self, cpu_ms: f64) {
        if cpu_ms.is_finite() && cpu_ms > 0.0 {
            self.cpu_ms = cpu_ms;
        }
    }

    /// 上传额度是否已用尽。
    pub fn uploads_exhausted(&self, budget: &FrameBudget) -> bool {
        self.uploads >= budget.max_uploads_per_frame
    }

    /// 请求额度是否已用尽。
    pub fn requests_exhausted(&self, budget: &FrameBudget) -> bool {
        self.requests >= budget.max_requests_per_frame
    }

    /// 是否超预算（CPU 耗时超过预算或 draw call 超过上限）。
    ///
    /// 上传/请求数由 [`try_upload`](Self::try_upload)/[`try_requests`](Self::try_requests)
    /// 限额控制，不视为超预算。
    pub fn over_budget(&self, budget: &FrameBudget) -> bool {
        self.cpu_ms > budget.cpu_budget_ms || self.draw_calls > budget.max_draw_calls
    }
}
