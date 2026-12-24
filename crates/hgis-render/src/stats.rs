//! 帧率统计：不依赖 GPU 的纯逻辑帧计时器（供画布与测试使用）。
//!
//! - 以帧起始时间计算相邻帧间隔，滚动窗口（[`FPS_WINDOW`] 帧）计算平均/最小/最大 FPS；
//! - 同时维护已呈现帧数、表面过期/重建次数等计数器；
//! - 首帧无上一帧间隔，瞬时/平均/最小/最大 FPS 均记 0。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 滚动 FPS 窗口大小（帧间隔数量）。
pub const FPS_WINDOW: usize = 60;

/// 一帧完整统计快照（计时 + 计数器 + 表面状态）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameStats {
    /// 帧序号（从 1 开始；尚未渲染为 0）。
    pub frame_index: u64,
    /// 本帧 CPU 提交耗时（毫秒）。
    pub frame_time_ms: f64,
    /// 与上一帧起始的间隔（毫秒；首帧为 0）。
    pub frame_interval_ms: f64,
    /// 瞬时 FPS。
    pub instant_fps: f64,
    /// 滚动窗口平均 FPS。
    pub average_fps: f64,
    /// 窗口内最小 FPS。
    pub min_fps: f64,
    /// 窗口内最大 FPS。
    pub max_fps: f64,
    /// 成功呈现帧数。
    pub frames_presented: u64,
    /// 表面过期/丢失次数。
    pub surface_outdated: u64,
    /// 表面重新配置次数（含尺寸变化与过期重建）。
    pub size_reconfigures: u64,
    /// 当前表面物理宽度（像素）。
    pub width: u32,
    /// 当前表面物理高度（像素）。
    pub height: u32,
    /// 当前 DPI 缩放因子。
    pub scale_factor: f64,
}

/// 单帧计时结果（由 [`FpsMeter::record_frame`] 返回）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTiming {
    /// 帧序号（从 1 开始）。
    pub frame_index: u64,
    /// 与上一帧起始的间隔（毫秒；首帧为 0）。
    pub frame_interval_ms: f64,
    /// 瞬时 FPS（`1000 / frame_interval_ms`；首帧或零间隔为 0）。
    pub instant_fps: f64,
    /// 滚动窗口平均 FPS（按总时长/间隔数计算；无间隔为 0）。
    pub average_fps: f64,
    /// 窗口内最小 FPS（对应最大帧间隔；无间隔为 0）。
    pub min_fps: f64,
    /// 窗口内最大 FPS（对应最小正帧间隔；无间隔为 0）。
    pub max_fps: f64,
    /// 本帧 CPU 耗时（毫秒）。
    pub frame_time_ms: f64,
}

/// 帧率计时器（维护滚动窗口与计数器）。
#[derive(Debug, Clone, Default)]
pub struct FpsMeter {
    intervals: VecDeque<Duration>,
    last_start: Option<Instant>,
    frame_index: u64,
    frames_presented: u64,
    surface_outdated: u64,
    size_reconfigures: u64,
}

impl FpsMeter {
    /// 新建空计时器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 重置全部计时窗口与计数器。
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// 记录一帧开始（`start` 为该帧起始时刻，`cpu_time` 为本帧 CPU 提交耗时）。
    pub fn record_frame(&mut self, start: Instant, cpu_time: Duration) -> FrameTiming {
        self.frame_index += 1;
        let interval = self
            .last_start
            .map(|previous| start.saturating_duration_since(previous))
            .filter(|interval| !interval.is_zero());
        self.last_start = Some(start);
        if let Some(interval) = interval {
            if self.intervals.len() >= FPS_WINDOW {
                self.intervals.pop_front();
            }
            self.intervals.push_back(interval);
        }

        let instant_fps = interval
            .map(|interval| 1.0 / interval.as_secs_f64())
            .unwrap_or(0.0);
        let (average_fps, min_fps, max_fps) = if self.intervals.is_empty() {
            (0.0, 0.0, 0.0)
        } else {
            let total: Duration = self.intervals.iter().copied().sum();
            let count = self.intervals.len() as f64;
            let average = if total.is_zero() {
                0.0
            } else {
                count / total.as_secs_f64()
            };
            let min_interval = self
                .intervals
                .iter()
                .copied()
                .min()
                .unwrap_or_else(Duration::default);
            let max_interval = self
                .intervals
                .iter()
                .copied()
                .max()
                .unwrap_or_else(Duration::default);
            let max_fps = if min_interval.is_zero() {
                0.0
            } else {
                1.0 / min_interval.as_secs_f64()
            };
            let min_fps = if max_interval.is_zero() {
                0.0
            } else {
                1.0 / max_interval.as_secs_f64()
            };
            (average, min_fps, max_fps)
        };
        FrameTiming {
            frame_index: self.frame_index,
            frame_interval_ms: interval.map_or(0.0, |interval| interval.as_secs_f64() * 1000.0),
            instant_fps,
            average_fps,
            min_fps,
            max_fps,
            frame_time_ms: cpu_time.as_secs_f64() * 1000.0,
        }
    }

    /// 记录一次成功呈现（`frames_presented += 1`）。
    pub fn note_presented(&mut self) {
        self.frames_presented += 1;
    }

    /// 记录一次表面过期/丢失（`surface_outdated += 1`）。
    pub fn note_outdated(&mut self) {
        self.surface_outdated += 1;
    }

    /// 记录一次表面重新配置（`size_reconfigures += 1`）。
    pub fn note_reconfigure(&mut self) {
        self.size_reconfigures += 1;
    }

    /// 已记录帧数。
    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// 成功呈现帧数。
    pub fn frames_presented(&self) -> u64 {
        self.frames_presented
    }

    /// 表面过期/丢失次数。
    pub fn surface_outdated(&self) -> u64 {
        self.surface_outdated
    }

    /// 表面重新配置次数。
    pub fn size_reconfigures(&self) -> u64 {
        self.size_reconfigures
    }

    /// 当前窗口内记录的帧间隔数量。
    pub fn interval_count(&self) -> usize {
        self.intervals.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_first_frame_has_no_fps_and_counts_present() {
        let mut meter = FpsMeter::new();
        assert_eq!(meter.interval_count(), 0);
        let start = Instant::now();
        let timing = meter.record_frame(start, Duration::from_micros(250));
        assert_eq!(timing.frame_index, 1);
        assert_eq!(timing.frame_interval_ms, 0.0);
        assert_eq!(timing.instant_fps, 0.0);
        assert_eq!(timing.average_fps, 0.0);
        assert_eq!(timing.min_fps, 0.0);
        assert_eq!(timing.max_fps, 0.0);
        assert!((timing.frame_time_ms - 0.25).abs() < 1e-9);
        assert_eq!(meter.interval_count(), 0);
        assert_eq!(meter.frames_presented(), 0);
        meter.note_presented();
        meter.note_outdated();
        meter.note_reconfigure();
        assert_eq!(meter.frames_presented(), 1);
        assert_eq!(meter.surface_outdated(), 1);
        assert_eq!(meter.size_reconfigures(), 1);
        assert_eq!(meter.frame_index(), 1);
    }

    #[test]
    fn stats_steady_60fps_window_and_average() {
        let mut meter = FpsMeter::new();
        let base = Instant::now();
        let step = Duration::from_millis(16);
        let mut timing = meter.record_frame(base, Duration::from_millis(1));
        assert_eq!(timing.frame_index, 1);
        for frame in 1..=90u32 {
            timing = meter.record_frame(base + step * frame, Duration::from_micros(500));
        }
        // 90 帧间隔记录，滚动窗口只保留最近 60 个
        assert_eq!(timing.frame_index, 91);
        assert_eq!(meter.interval_count(), FPS_WINDOW);
        assert!((timing.instant_fps - 62.5).abs() < 1e-6);
        assert!((timing.average_fps - 62.5).abs() < 1e-6);
        assert!((timing.min_fps - 62.5).abs() < 1e-6);
        assert!((timing.max_fps - 62.5).abs() < 1e-6);
        assert!((timing.frame_interval_ms - 16.0).abs() < 1e-9);
        assert!((timing.frame_time_ms - 0.5).abs() < 1e-9);
    }

    #[test]
    fn stats_mixed_intervals_min_max_average_and_reset() {
        let mut meter = FpsMeter::new();
        let base = Instant::now();
        let _ = meter.record_frame(base, Duration::ZERO);
        // 间隔: 10ms, 20ms, 30ms → 瞬时 100, 50, 33.333；平均 3/(0.06s)=50；最小 33.333；最大 100
        let intervals = [10u64, 20, 30];
        let mut elapsed = Duration::ZERO;
        let mut timing = None;
        for interval in intervals {
            elapsed += Duration::from_millis(interval);
            timing = Some(meter.record_frame(base + elapsed, Duration::from_millis(2)));
        }
        let timing = timing.expect("第三帧");
        assert_eq!(meter.interval_count(), 3);
        assert!((timing.instant_fps - 1000.0 / 30.0).abs() < 1e-6);
        assert!((timing.average_fps - 50.0).abs() < 1e-6);
        assert!((timing.max_fps - 100.0).abs() < 1e-6);
        assert!((timing.min_fps - 1000.0 / 30.0).abs() < 1e-6);

        // 零间隔（同一时刻重复调用）不计入窗口
        let _ = meter.record_frame(base + elapsed, Duration::ZERO);
        assert_eq!(meter.interval_count(), 3);

        meter.reset();
        assert_eq!(meter.interval_count(), 0);
        assert_eq!(meter.frame_index(), 0);
        assert_eq!(meter.frames_presented(), 0);
        assert_eq!(meter.surface_outdated(), 0);
        assert_eq!(meter.size_reconfigures(), 0);
    }
}
