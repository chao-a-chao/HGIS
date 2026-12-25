//! 渲染调度：脏标记、按需渲染、帧预算与降级、后台预取预测、性能 HUD 数据。
//!
//! - **脏标记**（[`DirtyFlags`]/[`DirtyReason`]）：相机、图层、数据、样式、尺寸、异步资源、显式请求
//!   按位记录；[`RenderScheduler::begin_frame`] 在按需模式下无脏且无待接入资源时返回
//!   [`FrameDecision::Skip`]，调用方不获取表面、不提交 GPU（空闲不耗电）；
//! - **帧预算**（[`FrameBudget`]/[`FrameBudgetState`]）：限制单帧 CPU 提交耗时、上传数、后台请求数与
//!   draw call 数；连续超预算时 [`RenderScheduler::end_frame`] 逐级降级
//!   （[`DegradeAction`]：减少预取 → 降低 LOD → 跳过标注），恢复后逐级回升；
//! - **后台预取**（[`ViewportPredictor`]/[`PrefetchQueue`]）：按相机移动方向预测下一视口；
//!   有界队列 + 工作线程 + 代次取消，渲染线程非阻塞提交/取回；
//! - **HUD**（[`HudSnapshot`]）：帧率、批次、draw call、图元、显存估算（[`VramTracker`]）、预取与
//!   降级状态，[`HudSnapshot::format_text`] 生成多行文本。
//!
//! 典型按需帧循环（Swift 显示链接 / 画布）：
//!
//! ```text
//! loop {
//!     match scheduler.begin_frame(now) {
//!         FrameDecision::Skip { next_poll_in } => { /* 空闲：停显示链接/等待轮询 */ }
//!         FrameDecision::Render { reasons, degrade } => {
//!             // 按 degrade 调整预取/LOD/标注；按 budget_state 限额上传/请求
//!             let cpu_ms = render(...);
//!             scheduler.end_frame(FrameOutcome { cpu_ms, draw_calls, ..Default::default() });
//!         }
//!     }
//! }
//! ```

pub mod budget;
pub mod dirty;
pub mod hud;
pub mod prefetch;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use hgis_core::{HgisError, Result};

pub use budget::{DegradeAction, FrameBudget, FrameBudgetState};
pub use dirty::{DirtyFlags, DirtyReason};
pub use hud::{HudInputs, HudSnapshot, VramCategory, VramTracker, VramUsage, format_bytes};
pub use prefetch::{PrefetchPlan, PrefetchQueue, PrefetchResult, PrefetchStats, ViewportPredictor};

use crate::camera::Camera;

/// 默认目标帧间隔（毫秒，60fps）。
pub const DEFAULT_TARGET_FRAME_MS: f64 = 1000.0 / 60.0;
/// 默认 CPU 提交预算（毫秒，为 GPU 与合成留出余量）。
pub const DEFAULT_CPU_BUDGET_MS: f64 = 8.0;
/// 默认空闲轮询间隔（毫秒，空闲时检查后台结果/外部请求的频率）。
pub const DEFAULT_IDLE_POLL_MS: u64 = 250;
/// 默认预取提前量（毫秒）。
pub const DEFAULT_MOTION_HORIZON_MS: f64 = 200.0;
/// 默认显存预算（256 MiB）。
pub const DEFAULT_VRAM_BUDGET: usize = 256 * 1024 * 1024;
/// 默认连续超预算帧数阈值（达到后降一级）。
pub const DEFAULT_DEGRADE_AFTER_FRAMES: u32 = 2;
/// 默认连续正常帧数阈值（达到后恢复一级）。
pub const DEFAULT_RECOVER_AFTER_FRAMES: u32 = 30;

/// 渲染模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RenderMode {
    /// 按需渲染：仅在有脏标记/待接入资源时渲染，空闲跳过（默认）。
    #[default]
    OnDemand,
    /// 连续渲染：每个显示周期都渲染（用于动画/连续交互）。
    Continuous,
}

impl RenderMode {
    /// 中文标签。
    pub const fn label(self) -> &'static str {
        match self {
            RenderMode::OnDemand => "按需",
            RenderMode::Continuous => "连续",
        }
    }
}

/// 调度配置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SchedulerConfig {
    /// 渲染模式（默认按需）。
    pub mode: RenderMode,
    /// 帧预算。
    pub budget: FrameBudget,
    /// 空闲轮询间隔（毫秒，1..=5000）。
    pub idle_poll_ms: u64,
    /// 连续超预算多少帧后降一级（1..=600）。
    pub degrade_after_frames: u32,
    /// 连续未超预算多少帧后恢复一级（1..=3600）。
    pub recover_after_frames: u32,
    /// 预取预测提前量（毫秒，0..=5000）。
    pub motion_horizon_ms: f64,
    /// 静止速度阈值（屏幕像素/秒，≥ 0）。
    pub min_motion_px_per_s: f64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            mode: RenderMode::OnDemand,
            budget: FrameBudget::default(),
            idle_poll_ms: DEFAULT_IDLE_POLL_MS,
            degrade_after_frames: DEFAULT_DEGRADE_AFTER_FRAMES,
            recover_after_frames: DEFAULT_RECOVER_AFTER_FRAMES,
            motion_horizon_ms: DEFAULT_MOTION_HORIZON_MS,
            min_motion_px_per_s: prefetch::DEFAULT_MIN_SPEED_PX,
        }
    }
}

impl SchedulerConfig {
    /// 默认配置。
    pub fn new() -> Self {
        Self::default()
    }

    /// 校验配置（预算、轮询间隔、降级/恢复阈值、预测参数）。
    pub fn validate(&self) -> Result<()> {
        self.budget.validate()?;
        if !(1..=5000).contains(&self.idle_poll_ms) {
            return Err(HgisError::InvalidInput(format!(
                "空闲轮询间隔必须在 1..=5000 ms 之间，实际 {}",
                self.idle_poll_ms
            )));
        }
        if !(1..=600).contains(&self.degrade_after_frames) {
            return Err(HgisError::InvalidInput(format!(
                "降级阈值必须在 1..=600 帧之间，实际 {}",
                self.degrade_after_frames
            )));
        }
        if !(1..=3600).contains(&self.recover_after_frames) {
            return Err(HgisError::InvalidInput(format!(
                "恢复阈值必须在 1..=3600 帧之间，实际 {}",
                self.recover_after_frames
            )));
        }
        ViewportPredictor::new(self.motion_horizon_ms, self.min_motion_px_per_s)?;
        Ok(())
    }

    /// 设置渲染模式。
    pub fn with_mode(mut self, mode: RenderMode) -> Self {
        self.mode = mode;
        self
    }

    /// 设置帧预算。
    pub fn with_budget(mut self, budget: FrameBudget) -> Self {
        self.budget = budget;
        self
    }

    /// 设置空闲轮询间隔（毫秒）。
    pub fn with_idle_poll_ms(mut self, ms: u64) -> Self {
        self.idle_poll_ms = ms;
        self
    }

    /// 设置降级阈值（连续超预算帧数）。
    pub fn with_degrade_after_frames(mut self, frames: u32) -> Self {
        self.degrade_after_frames = frames;
        self
    }

    /// 设置恢复阈值（连续正常帧数）。
    pub fn with_recover_after_frames(mut self, frames: u32) -> Self {
        self.recover_after_frames = frames;
        self
    }

    /// 设置预取预测提前量（毫秒）。
    pub fn with_motion_horizon_ms(mut self, ms: f64) -> Self {
        self.motion_horizon_ms = ms;
        self
    }

    /// 设置静止速度阈值（屏幕像素/秒）。
    pub fn with_min_motion_px_per_s(mut self, px: f64) -> Self {
        self.min_motion_px_per_s = px;
        self
    }
}

/// 帧决策（[`RenderScheduler::begin_frame`] 返回）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameDecision {
    /// 本帧需要渲染。
    Render {
        /// 触发本次渲染的脏原因（连续模式下可能为空）。
        reasons: DirtyFlags,
        /// 本帧生效的降级动作。
        degrade: DegradeAction,
    },
    /// 本帧跳过（空闲）。
    Skip {
        /// 建议下次检查后台结果/外部请求的间隔。
        next_poll_in: Duration,
    },
}

impl FrameDecision {
    /// 是否需要渲染。
    pub const fn is_render(&self) -> bool {
        matches!(self, FrameDecision::Render { .. })
    }

    /// 是否需要跳过。
    pub const fn is_skip(&self) -> bool {
        matches!(self, FrameDecision::Skip { .. })
    }

    /// 脏原因（跳过时为空集）。
    pub const fn reasons(&self) -> DirtyFlags {
        match self {
            FrameDecision::Render { reasons, .. } => *reasons,
            FrameDecision::Skip { .. } => DirtyFlags::EMPTY,
        }
    }

    /// 降级动作（跳过时为 `None`）。
    pub const fn degrade(&self) -> DegradeAction {
        match self {
            FrameDecision::Render { degrade, .. } => *degrade,
            FrameDecision::Skip { .. } => DegradeAction::None,
        }
    }
}

/// 帧结束报告（[`RenderScheduler::end_frame`] 的输入）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameOutcome {
    /// 本帧 CPU 提交耗时（毫秒）。
    pub cpu_ms: f64,
    /// 本帧实际上传/解码资源数。
    pub uploads: usize,
    /// 本帧实际提交的后台请求数。
    pub requests: usize,
    /// 本帧 draw call 数。
    pub draw_calls: u32,
    /// 是否成功呈现（仅用于外部记录，不参与预算判断）。
    pub presented: bool,
}

/// 调度统计快照。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SchedulerStats {
    /// 渲染模式。
    pub mode: RenderMode,
    /// 当前是否空闲（按需模式下无需渲染）。
    pub idle: bool,
    /// 当前降级动作。
    pub degrade: DegradeAction,
    /// 已渲染帧数。
    pub frames_rendered: u64,
    /// 已跳过帧数。
    pub frames_skipped: u64,
    /// 超预算帧数。
    pub over_budget_frames: u64,
    /// 降级次数。
    pub degrade_events: u64,
    /// 恢复次数。
    pub recover_events: u64,
    /// 待接入的后台预取结果数。
    pub prefetch_pending: usize,
    /// 最近一次渲染的脏原因。
    pub last_reasons: DirtyFlags,
    /// 当前帧预算消耗状态。
    pub budget: FrameBudgetState,
}

/// 渲染调度器：脏标记 + 按需渲染决策 + 帧预算/降级 + 相机运动预测。
#[derive(Debug, Clone)]
pub struct RenderScheduler {
    config: SchedulerConfig,
    dirty: DirtyFlags,
    last_reasons: DirtyFlags,
    budget_state: FrameBudgetState,
    degrade: DegradeAction,
    over_budget_streak: u32,
    under_budget_streak: u32,
    over_budget_frames: u64,
    degrade_events: u64,
    recover_events: u64,
    frames_rendered: u64,
    frames_skipped: u64,
    in_frame: bool,
    prefetch_pending: usize,
    last_render_at: Option<Instant>,
    idle_since: Option<Instant>,
    predictor: ViewportPredictor,
    last_prediction: Option<PrefetchPlan>,
}

impl Default for RenderScheduler {
    fn default() -> Self {
        Self::from_validated(SchedulerConfig::default(), ViewportPredictor::default())
    }
}

impl RenderScheduler {
    /// 按配置创建调度器（校验配置）。
    pub fn new(config: SchedulerConfig) -> Result<Self> {
        config.validate()?;
        let predictor =
            ViewportPredictor::new(config.motion_horizon_ms, config.min_motion_px_per_s)?;
        Ok(Self::from_validated(config, predictor))
    }

    fn from_validated(config: SchedulerConfig, predictor: ViewportPredictor) -> Self {
        Self {
            config,
            dirty: DirtyFlags::EMPTY,
            last_reasons: DirtyFlags::EMPTY,
            budget_state: FrameBudgetState::new(),
            degrade: DegradeAction::None,
            over_budget_streak: 0,
            under_budget_streak: 0,
            over_budget_frames: 0,
            degrade_events: 0,
            recover_events: 0,
            frames_rendered: 0,
            frames_skipped: 0,
            in_frame: false,
            prefetch_pending: 0,
            last_render_at: None,
            idle_since: None,
            predictor,
            last_prediction: None,
        }
    }

    /// 当前配置。
    pub fn config(&self) -> &SchedulerConfig {
        &self.config
    }

    /// 当前帧预算。
    pub fn budget(&self) -> &FrameBudget {
        &self.config.budget
    }

    /// 当前渲染模式。
    pub fn mode(&self) -> RenderMode {
        self.config.mode
    }

    /// 切换渲染模式；切到按需模式时标记显式脏，确保切换后的首帧按新状态重绘一次。
    pub fn set_mode(&mut self, mode: RenderMode) {
        if self.config.mode != mode {
            self.config.mode = mode;
            self.dirty.set_reason(DirtyReason::Explicit);
        }
    }

    /// 当前降级动作。
    pub fn degrade(&self) -> DegradeAction {
        self.degrade
    }

    /// 当前脏标记。
    pub fn dirty(&self) -> DirtyFlags {
        self.dirty
    }

    /// 是否有待重绘的脏标记。
    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// 当前是否空闲（无需渲染：按需模式下无脏且无待接入资源）。
    pub fn is_idle(&self) -> bool {
        !self.needs_frame()
    }

    /// 是否需要下一帧：连续模式、有脏标记或存在待接入的后台预取结果。
    pub fn needs_frame(&self) -> bool {
        self.config.mode == RenderMode::Continuous
            || !self.dirty.is_empty()
            || self.prefetch_pending > 0
    }

    /// 最近一次渲染的脏原因。
    pub fn last_reasons(&self) -> DirtyFlags {
        self.last_reasons
    }

    /// 当前帧预算消耗状态。
    pub fn budget_state(&self) -> &FrameBudgetState {
        &self.budget_state
    }

    /// 最近一次开始渲染的时刻。
    pub fn last_render_at(&self) -> Option<Instant> {
        self.last_render_at
    }

    /// 进入空闲状态的时刻（当前非空闲时为 `None`）。
    pub fn idle_since(&self) -> Option<Instant> {
        self.idle_since
    }

    /// 最近一次相机运动预测结果。
    pub fn last_prefetch_plan(&self) -> Option<&PrefetchPlan> {
        self.last_prediction.as_ref()
    }

    /// 标记脏原因（按位合并）。
    pub fn mark_dirty(&mut self, flags: DirtyFlags) {
        self.dirty |= flags;
    }

    /// 标记单个脏原因。
    pub fn mark_reason(&mut self, reason: DirtyReason) {
        self.dirty.set_reason(reason);
    }

    /// 显式请求重绘。
    pub fn request_redraw(&mut self) {
        self.dirty.set_reason(DirtyReason::Explicit);
    }

    /// 清除全部脏标记（不触发渲染）。
    pub fn clear_dirty(&mut self) {
        self.dirty = DirtyFlags::EMPTY;
    }

    /// 设置待接入的后台预取结果数；`> 0` 时标记 [`DirtyReason::Resource`] 脏。
    ///
    /// 调用方取走并接入结果后应更新该值（如减量或置 0）。
    pub fn set_prefetch_pending(&mut self, pending: usize) {
        self.prefetch_pending = pending;
        if pending > 0 {
            self.dirty.set_reason(DirtyReason::Resource);
        }
    }

    /// 待接入的后台预取结果数。
    pub fn prefetch_pending(&self) -> usize {
        self.prefetch_pending
    }

    /// 观测一次相机状态：更新运动预测；预测到移动时标记 [`DirtyReason::Camera`] 脏。
    pub fn observe_camera(&mut self, camera: &Camera, now: Instant) -> Option<PrefetchPlan> {
        let plan = self.predictor.observe(camera, now);
        if plan.is_some() {
            self.dirty.set_reason(DirtyReason::Camera);
        }
        self.last_prediction = plan.clone();
        plan
    }

    /// 重置相机运动预测（窗口切换/相机跳变后调用）。
    pub fn reset_motion(&mut self) {
        self.predictor.reset();
        self.last_prediction = None;
    }

    /// 开始一帧：决定渲染或跳过。
    ///
    /// - 按需模式：无脏标记且 `prefetch_pending == 0` → [`FrameDecision::Skip`]（`frames_skipped += 1`，
    ///   记录 `idle_since`），不重置预算、不消耗任何 GPU 工作；
    /// - 渲染：清空脏标记、重置帧预算消耗、`frames_rendered += 1`，返回本帧脏原因与当前降级动作。
    ///   仅因 `prefetch_pending > 0` 触发时脏原因记为 [`DirtyFlags::RESOURCE`]。
    pub fn begin_frame(&mut self, now: Instant) -> FrameDecision {
        if self.in_frame {
            // 上一帧未调用 end_frame：直接放弃其未完成状态
            self.in_frame = false;
        }
        let pending_only = self.dirty.is_empty() && self.prefetch_pending > 0;
        let should_render =
            self.config.mode == RenderMode::Continuous || !self.dirty.is_empty() || pending_only;
        if !should_render {
            self.frames_skipped += 1;
            if self.idle_since.is_none() {
                self.idle_since = Some(now);
            }
            return FrameDecision::Skip {
                next_poll_in: Duration::from_millis(self.config.idle_poll_ms.max(1)),
            };
        }
        let reasons = if pending_only {
            DirtyFlags::RESOURCE
        } else {
            self.dirty
        };
        self.idle_since = None;
        self.dirty = DirtyFlags::EMPTY;
        self.last_reasons = reasons;
        self.budget_state.begin();
        self.frames_rendered += 1;
        self.last_render_at = Some(now);
        self.in_frame = true;
        FrameDecision::Render {
            reasons,
            degrade: self.degrade,
        }
    }

    /// 结束一帧：记录实际消耗并更新降级状态，返回本帧生效的降级动作。
    ///
    /// 超预算判定：CPU 耗时超过 `cpu_budget_ms`、draw call 超过 `max_draw_calls`、
    /// 上传数超过 `max_uploads_per_frame` 或请求数超过 `max_requests_per_frame`。
    /// 连续 `degrade_after_frames` 帧超预算降一级；连续 `recover_after_frames` 帧未超预算恢复一级。
    pub fn end_frame(&mut self, outcome: FrameOutcome) -> DegradeAction {
        self.in_frame = false;
        self.record_outcome(outcome)
    }

    /// 记录一帧强制渲染（`render_frame`/`render_scene_frame` 等不经过 `begin_frame` 的路径）：
    /// 计入 `frames_rendered`、按报告值更新预算与降级，不清除现有脏标记（保留给后续按需帧）。
    pub fn note_forced_frame(&mut self, now: Instant, outcome: FrameOutcome) -> DegradeAction {
        self.in_frame = false;
        self.frames_rendered += 1;
        self.last_render_at = Some(now);
        self.last_reasons = DirtyFlags::EXPLICIT;
        self.idle_since = None;
        self.record_outcome(outcome)
    }

    /// 以帧结束报告为准记录本帧消耗并更新降级状态。
    fn record_outcome(&mut self, outcome: FrameOutcome) -> DegradeAction {
        // 以帧结束报告为准重建本帧消耗（帧中未逐项调用 try_upload/try_requests 时也能正确统计）
        self.budget_state.begin();
        self.budget_state.record_uploads(outcome.uploads);
        self.budget_state.record_requests(outcome.requests);
        self.budget_state.record_draw_calls(outcome.draw_calls);
        self.budget_state.record_cpu_ms(outcome.cpu_ms);
        let budget = &self.config.budget;
        let over = outcome.cpu_ms.is_finite() && outcome.cpu_ms > budget.cpu_budget_ms
            || outcome.draw_calls > budget.max_draw_calls
            || outcome.uploads > budget.max_uploads_per_frame
            || outcome.requests > budget.max_requests_per_frame;
        if over {
            self.over_budget_frames += 1;
            self.over_budget_streak += 1;
            self.under_budget_streak = 0;
            if self.over_budget_streak >= self.config.degrade_after_frames.max(1) {
                let next = self.degrade.next();
                if next != self.degrade {
                    self.degrade = next;
                    self.degrade_events += 1;
                }
                self.over_budget_streak = 0;
            }
        } else {
            self.over_budget_streak = 0;
            if self.degrade.is_degraded() {
                self.under_budget_streak += 1;
                if self.under_budget_streak >= self.config.recover_after_frames.max(1) {
                    self.degrade = self.degrade.previous();
                    self.recover_events += 1;
                    self.under_budget_streak = 0;
                }
            } else {
                self.under_budget_streak = 0;
            }
        }
        self.degrade
    }

    /// 调度统计快照。
    pub fn stats(&self) -> SchedulerStats {
        SchedulerStats {
            mode: self.config.mode,
            idle: self.is_idle(),
            degrade: self.degrade,
            frames_rendered: self.frames_rendered,
            frames_skipped: self.frames_skipped,
            over_budget_frames: self.over_budget_frames,
            degrade_events: self.degrade_events,
            recover_events: self.recover_events,
            prefetch_pending: self.prefetch_pending,
            last_reasons: self.last_reasons,
            budget: self.budget_state,
        }
    }

    /// 重置调度器（清脏、清统计、恢复正常降级、重置预测器；保留配置）。
    pub fn reset(&mut self) {
        let config = self.config;
        let predictor =
            ViewportPredictor::new(config.motion_horizon_ms, config.min_motion_px_per_s)
                .unwrap_or_default();
        *self = Self::from_validated(config, predictor);
    }
}
