//! 后台预取：视口移动方向预测（[`ViewportPredictor`]）与有界后台预取队列（[`PrefetchQueue`]）。
//!
//! - 预测：根据相邻相机采样（中心 + 缩放）计算平滑速度，按提前量 `horizon_ms` 预测下一视口中心/缩放；
//!   速度低于阈值视为静止不预取；预测结果供 LOD/栅格预取按方向优先排序；
//! - 队列：固定工作线程 + 有界任务队列 + 代次取消（`cancel_before` 丢弃过期任务与结果）+
//!   结果回传（`try_recv`/`drain`）；渲染线程只做非阻塞提交与取回，不阻塞在后台构建/IO 上。

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hgis_core::{HgisError, Result};

use crate::camera::{Camera, MAX_SCALE, MIN_SCALE};

/// 默认预取提前量（毫秒）。
pub const DEFAULT_HORIZON_MS: f64 = 200.0;
/// 默认运动速度阈值（屏幕像素/秒；低于此值视为静止）。
pub const DEFAULT_MIN_SPEED_PX: f64 = 4.0;
/// 速度指数平滑系数（新样本权重）。
const DEFAULT_SMOOTHING: f64 = 0.5;
/// 采样间隔上限（毫秒；超过视为停顿，重置速度）。
const MAX_SAMPLE_GAP_MS: f64 = 1000.0;

/// 视口运动预测结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PrefetchPlan {
    /// 预测视口中心（地图坐标）。
    pub predicted_center: [f64; 2],
    /// 预测缩放（每地图单位对应屏幕像素数）。
    pub predicted_scale: f64,
    /// 移动方向（单位向量；无移动为 `[0, 0]`）。
    pub direction: [f64; 2],
    /// 屏幕空间移动速度（像素/秒）。
    pub speed_px_per_s: f64,
    /// 提前量（世界单位，`|velocity| × horizon`）。
    pub lead_world: f64,
    /// 预测提前量（毫秒）。
    pub horizon_ms: f64,
}

#[derive(Debug, Clone, Copy)]
struct MotionSample {
    center: [f64; 2],
    scale: f64,
    time: Instant,
}

/// 视口运动预测器：输入相机采样，输出下一视口的预取方向与预测位置。
#[derive(Debug, Clone)]
pub struct ViewportPredictor {
    horizon_ms: f64,
    min_speed_px: f64,
    smoothing: f64,
    last: Option<MotionSample>,
    velocity: [f64; 2],
    zoom_rate: f64,
    has_velocity: bool,
}

impl Default for ViewportPredictor {
    fn default() -> Self {
        Self {
            horizon_ms: DEFAULT_HORIZON_MS,
            min_speed_px: DEFAULT_MIN_SPEED_PX,
            smoothing: DEFAULT_SMOOTHING,
            last: None,
            velocity: [0.0, 0.0],
            zoom_rate: 0.0,
            has_velocity: false,
        }
    }
}

impl ViewportPredictor {
    /// 新建预测器：`horizon_ms` 为预测提前量（0..=5000 毫秒），`min_speed_px` 为静止阈值（屏幕像素/秒，≥ 0）。
    pub fn new(horizon_ms: f64, min_speed_px: f64) -> Result<Self> {
        if !horizon_ms.is_finite() || !(0.0..=5000.0).contains(&horizon_ms) {
            return Err(HgisError::InvalidInput(format!(
                "预取提前量必须有限且在 0..=5000 ms 之间，实际 {horizon_ms}"
            )));
        }
        if !min_speed_px.is_finite() || min_speed_px < 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "静止速度阈值必须有限且 ≥ 0，实际 {min_speed_px}"
            )));
        }
        Ok(Self {
            horizon_ms,
            min_speed_px,
            smoothing: DEFAULT_SMOOTHING,
            last: None,
            velocity: [0.0, 0.0],
            zoom_rate: 0.0,
            has_velocity: false,
        })
    }

    /// 预取提前量（毫秒）。
    pub fn horizon_ms(&self) -> f64 {
        self.horizon_ms
    }

    /// 静止速度阈值（屏幕像素/秒）。
    pub fn min_speed_px(&self) -> f64 {
        self.min_speed_px
    }

    /// 当前平滑速度（世界单位/秒）。
    pub fn velocity(&self) -> [f64; 2] {
        self.velocity
    }

    /// 当前是否处于移动状态（速度折算到屏幕后超过阈值）。
    pub fn is_moving(&self) -> bool {
        let speed = self.velocity[0].hypot(self.velocity[1]);
        let scale = self.last.map_or(1.0, |sample| sample.scale);
        speed * scale >= self.min_speed_px
    }

    /// 重置采样与速度（相机跳变/窗口切换/空闲恢复后调用）。
    pub fn reset(&mut self) {
        self.last = None;
        self.velocity = [0.0, 0.0];
        self.zoom_rate = 0.0;
        self.has_velocity = false;
    }

    /// 观测一次相机状态：返回预测计划（首次采样、采样间隔异常或静止时返回 `None`）。
    ///
    /// 同一时刻重复调用（间隔 < 1ms）会忽略本次采样并返回 `None`，避免除零。
    pub fn observe(&mut self, camera: &Camera, now: Instant) -> Option<PrefetchPlan> {
        let center = camera.center();
        let scale = camera.scale();
        let sample = MotionSample {
            center,
            scale,
            time: now,
        };
        let Some(last) = self.last else {
            self.last = Some(sample);
            return None;
        };
        let dt = now.saturating_duration_since(last.time).as_secs_f64();
        if dt < 1.0e-3 {
            return None;
        }
        if dt * 1000.0 > MAX_SAMPLE_GAP_MS {
            // 停顿过久：重置基准与速度，避免用旧速度误预测
            self.last = Some(sample);
            self.velocity = [0.0, 0.0];
            self.zoom_rate = 0.0;
            self.has_velocity = false;
            return None;
        }
        let raw_velocity = [
            (center[0] - last.center[0]) / dt,
            (center[1] - last.center[1]) / dt,
        ];
        let raw_zoom_rate = (scale / last.scale).ln() / dt;
        if self.has_velocity {
            let keep = 1.0 - self.smoothing;
            self.velocity = [
                self.velocity[0] * keep + raw_velocity[0] * self.smoothing,
                self.velocity[1] * keep + raw_velocity[1] * self.smoothing,
            ];
            self.zoom_rate = self.zoom_rate * keep + raw_zoom_rate * self.smoothing;
        } else {
            self.velocity = raw_velocity;
            self.zoom_rate = raw_zoom_rate;
            self.has_velocity = true;
        }
        self.last = Some(sample);

        let speed_world = self.velocity[0].hypot(self.velocity[1]);
        let speed_px_per_s = speed_world * scale;
        let horizon_s = self.horizon_ms / 1000.0;
        // 平移或缩放任一在变化都应预取；静止且缩放不变才返回 None
        let zooming = horizon_s > 0.0 && self.zoom_rate.abs() > 1.0e-6;
        if speed_px_per_s < self.min_speed_px && !zooming {
            return None;
        }
        let predicted_center = [
            center[0] + self.velocity[0] * horizon_s,
            center[1] + self.velocity[1] * horizon_s,
        ];
        let zoom_factor = (self.zoom_rate * horizon_s).exp();
        let predicted_scale = if zoom_factor.is_finite() && zoom_factor > 0.0 {
            (scale * zoom_factor).clamp(MIN_SCALE, MAX_SCALE)
        } else {
            scale
        };
        let direction = if speed_world > 0.0 {
            [
                self.velocity[0] / speed_world,
                self.velocity[1] / speed_world,
            ]
        } else {
            [0.0, 0.0]
        };
        Some(PrefetchPlan {
            predicted_center,
            predicted_scale,
            direction,
            speed_px_per_s,
            lead_world: speed_world * horizon_s,
            horizon_ms: self.horizon_ms,
        })
    }
}

/// 预取任务结果。
#[derive(Debug)]
pub struct PrefetchResult<T> {
    /// 任务标识（如瓦片键/图层键，由提交方定义）。
    pub key: u64,
    /// 提交时的代次（用于过期判定）。
    pub generation: u64,
    /// 后台任务产出。
    pub value: T,
    /// 后台执行耗时（不含排队）。
    pub elapsed: Duration,
}

/// 后台预取队列统计（累计）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrefetchStats {
    /// 被接受并提交的任务数。
    pub submitted: u64,
    /// 已取回的有效结果数。
    pub completed: u64,
    /// 因代次过期或结果队列溢出被丢弃的结果数。
    pub dropped: u64,
    /// 因队列满/已关闭/代次已过期被拒绝的提交数。
    pub rejected: u64,
    /// 出队时因代次过期被跳过的任务数。
    pub cancelled: u64,
    /// 当前排队中任务数。
    pub pending: usize,
    /// 当前正在执行的任务数。
    pub inflight: usize,
}

type Job<T> = Box<dyn FnOnce() -> T + Send + 'static>;

struct JobEntry<T> {
    key: u64,
    generation: u64,
    task: Job<T>,
}

struct QueueState<T> {
    queue: VecDeque<JobEntry<T>>,
    results: VecDeque<PrefetchResult<T>>,
    min_generation: u64,
    shutdown: bool,
    inflight: usize,
    stats: PrefetchStats,
}

struct QueueShared<T> {
    state: Mutex<QueueState<T>>,
    condvar: Condvar,
    capacity: usize,
    result_capacity: usize,
}

impl<T> QueueShared<T> {
    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

fn worker_loop<T: Send + 'static>(shared: Arc<QueueShared<T>>) {
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                // 跳过代次过期的排队任务
                while let Some(front) = state.queue.front() {
                    if front.generation < state.min_generation {
                        state.queue.pop_front();
                        state.stats.cancelled += 1;
                    } else {
                        break;
                    }
                }
                if let Some(job) = state.queue.pop_front() {
                    state.inflight += 1;
                    state.stats.pending = state.queue.len();
                    state.stats.inflight = state.inflight;
                    break Some(job);
                }
                if state.shutdown {
                    break None;
                }
                state = shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
        };
        let Some(job) = job else {
            return;
        };
        let started = Instant::now();
        let value = (job.task)();
        let elapsed = started.elapsed();
        let mut state = shared.lock();
        state.inflight = state.inflight.saturating_sub(1);
        state.stats.inflight = state.inflight;
        if job.generation < state.min_generation {
            state.stats.dropped += 1;
        } else {
            if state.results.len() >= shared.result_capacity {
                state.results.pop_front();
                state.stats.dropped += 1;
            }
            state.results.push_back(PrefetchResult {
                key: job.key,
                generation: job.generation,
                value,
                elapsed,
            });
        }
    }
}

/// 通用后台预取队列：有界队列 + 工作线程池 + 代次取消 + 结果回传。
///
/// `T` 为任务产物类型（如构建好的瓦片、解码后的图像）；队列只负责调度与结果传递，
/// 不持有渲染资源。提交方为每次相机/数据变化递增代次，调用 [`cancel_before`](Self::cancel_before)
/// 使旧代次任务与结果失效。
pub struct PrefetchQueue<T: Send + 'static> {
    shared: Arc<QueueShared<T>>,
    workers: Vec<JoinHandle<()>>,
}

impl<T: Send + 'static> std::fmt::Debug for PrefetchQueue<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.lock();
        f.debug_struct("PrefetchQueue")
            .field("workers", &self.workers.len())
            .field("capacity", &self.shared.capacity)
            .field("pending", &state.queue.len())
            .field("inflight", &state.inflight)
            .field("results", &state.results.len())
            .field("min_generation", &state.min_generation)
            .finish()
    }
}

impl<T: Send + 'static> PrefetchQueue<T> {
    /// 创建队列并启动 `workers` 个工作线程（1..=8）；`capacity` 为排队上限（1..=4096）。
    pub fn new(workers: usize, capacity: usize) -> Result<Self> {
        if !(1..=8).contains(&workers) {
            return Err(HgisError::InvalidInput(format!(
                "预取工作线程数必须在 1..=8 之间，实际 {workers}"
            )));
        }
        if !(1..=4096).contains(&capacity) {
            return Err(HgisError::InvalidInput(format!(
                "预取队列容量必须在 1..=4096 之间，实际 {capacity}"
            )));
        }
        let shared = Arc::new(QueueShared {
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                results: VecDeque::new(),
                min_generation: 0,
                shutdown: false,
                inflight: 0,
                stats: PrefetchStats::default(),
            }),
            condvar: Condvar::new(),
            capacity,
            result_capacity: capacity.saturating_mul(4).max(16),
        });
        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("hgis-prefetch-{index}"))
                .spawn(move || worker_loop(shared))
                .map_err(|err| HgisError::Internal(format!("启动预取线程失败: {err}")))?;
            handles.push(handle);
        }
        Ok(Self {
            shared,
            workers: handles,
        })
    }

    /// 提交一个后台任务：`key` 为任务标识，`generation` 为代次。
    ///
    /// 队列已满、已关闭或 `generation` 已过期时拒绝并返回 `false`（`rejected += 1`）。
    pub fn submit<F>(&self, key: u64, generation: u64, task: F) -> bool
    where
        F: FnOnce() -> T + Send + 'static,
    {
        let mut state = self.shared.lock();
        if state.shutdown
            || generation < state.min_generation
            || state.queue.len() >= self.shared.capacity
        {
            state.stats.rejected += 1;
            return false;
        }
        state.queue.push_back(JobEntry {
            key,
            generation,
            task: Box::new(task),
        });
        state.stats.submitted += 1;
        state.stats.pending = state.queue.len();
        drop(state);
        self.shared.condvar.notify_one();
        true
    }

    /// 取消所有代次小于 `generation` 的任务与结果（排队任务出队时跳过，结果立即丢弃）。
    pub fn cancel_before(&self, generation: u64) {
        let mut state = self.shared.lock();
        if generation <= state.min_generation {
            return;
        }
        state.min_generation = generation;
        let mut cancelled = 0u64;
        state.queue.retain(|job| {
            if job.generation < generation {
                cancelled += 1;
                false
            } else {
                true
            }
        });
        state.stats.cancelled += cancelled;
        state.stats.pending = state.queue.len();
        let mut dropped = 0u64;
        state.results.retain(|result| {
            if result.generation < generation {
                dropped += 1;
                false
            } else {
                true
            }
        });
        state.stats.dropped += dropped;
    }

    /// 当前生效的最小代次（低于它的任务/结果被取消）。
    pub fn min_generation(&self) -> u64 {
        self.shared.lock().min_generation
    }

    /// 非阻塞取回一个有效结果；无结果返回 `None`。
    pub fn try_recv(&self) -> Option<PrefetchResult<T>> {
        let mut state = self.shared.lock();
        let result = state.results.pop_front();
        if result.is_some() {
            state.stats.completed += 1;
        }
        result
    }

    /// 取回当前全部有效结果。
    pub fn drain(&self) -> Vec<PrefetchResult<T>> {
        let mut state = self.shared.lock();
        let results: Vec<_> = state.results.drain(..).collect();
        state.stats.completed += results.len() as u64;
        results
    }

    /// 队列统计快照。
    pub fn stats(&self) -> PrefetchStats {
        let state = self.shared.lock();
        let mut stats = state.stats;
        stats.pending = state.queue.len();
        stats.inflight = state.inflight;
        stats
    }

    /// 排队中任务数。
    pub fn pending(&self) -> usize {
        self.shared.lock().queue.len()
    }

    /// 正在执行的任务数。
    pub fn inflight(&self) -> usize {
        self.shared.lock().inflight
    }

    /// 队列容量（排队上限）。
    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }
}

impl<T: Send + 'static> Drop for PrefetchQueue<T> {
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock();
            state.shutdown = true;
        }
        self.shared.condvar.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}
