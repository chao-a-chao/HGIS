//! 性能 HUD：帧率、批次、显存、预取与调度状态快照及文本格式化。
//!
//! [`HudSnapshot`] 是纯数据快照（不依赖 GPU），由画布或上层从 [`crate::stats::FrameStats`]、
//! [`crate::scene::SceneStats`]、栅格/文字/预取统计与调度器状态汇总；[`HudSnapshot::format_text`]
//! 生成多行等宽文本，供应用内 HUD 叠加层与日志/验收记录直接显示。

use crate::scene::PrimitiveCounts;

use super::budget::DegradeAction;
use super::dirty::DirtyFlags;
use super::prefetch::PrefetchStats;
use super::{DEFAULT_CPU_BUDGET_MS, DEFAULT_TARGET_FRAME_MS, DEFAULT_VRAM_BUDGET, RenderMode};

/// 显存估算类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VramCategory {
    /// 顶点/实例/索引/统一缓冲。
    Buffers,
    /// 纹理（栅格瓦片、mip 链、渲染目标等）。
    Textures,
    /// 字形 SDF 图集。
    GlyphAtlas,
    /// 其他 GPU 资源。
    Other,
}

impl VramCategory {
    /// 全部类别。
    pub const ALL: [VramCategory; 4] = [
        VramCategory::Buffers,
        VramCategory::Textures,
        VramCategory::GlyphAtlas,
        VramCategory::Other,
    ];

    /// 中文标签。
    pub const fn label(self) -> &'static str {
        match self {
            VramCategory::Buffers => "缓冲",
            VramCategory::Textures => "纹理",
            VramCategory::GlyphAtlas => "图集",
            VramCategory::Other => "其他",
        }
    }
}

/// 显存用量估算（字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VramUsage {
    /// 缓冲字节数。
    pub buffers_bytes: usize,
    /// 纹理字节数。
    pub textures_bytes: usize,
    /// 字形图集字节数。
    pub glyph_atlas_bytes: usize,
    /// 其他资源字节数。
    pub other_bytes: usize,
}

impl VramUsage {
    /// 合计字节数（饱和加法）。
    pub fn total(&self) -> usize {
        self.buffers_bytes
            .saturating_add(self.textures_bytes)
            .saturating_add(self.glyph_atlas_bytes)
            .saturating_add(self.other_bytes)
    }

    /// 读取某类别字节数。
    pub fn get(&self, category: VramCategory) -> usize {
        match category {
            VramCategory::Buffers => self.buffers_bytes,
            VramCategory::Textures => self.textures_bytes,
            VramCategory::GlyphAtlas => self.glyph_atlas_bytes,
            VramCategory::Other => self.other_bytes,
        }
    }

    /// 设置某类别字节数。
    pub fn set(&mut self, category: VramCategory, bytes: usize) {
        match category {
            VramCategory::Buffers => self.buffers_bytes = bytes,
            VramCategory::Textures => self.textures_bytes = bytes,
            VramCategory::GlyphAtlas => self.glyph_atlas_bytes = bytes,
            VramCategory::Other => self.other_bytes = bytes,
        }
    }

    /// 按类别累加（饱和加法）。
    pub fn add(&mut self, other: &Self) {
        self.buffers_bytes = self.buffers_bytes.saturating_add(other.buffers_bytes);
        self.textures_bytes = self.textures_bytes.saturating_add(other.textures_bytes);
        self.glyph_atlas_bytes = self
            .glyph_atlas_bytes
            .saturating_add(other.glyph_atlas_bytes);
        self.other_bytes = self.other_bytes.saturating_add(other.other_bytes);
    }
}

/// 显存预算追踪器：按类别维护估算用量与预算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VramTracker {
    usage: VramUsage,
    budget_bytes: usize,
}

impl Default for VramTracker {
    fn default() -> Self {
        Self::new(DEFAULT_VRAM_BUDGET)
    }
}

impl VramTracker {
    /// 按预算新建追踪器（字节；0 视为无预算限制）。
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            usage: VramUsage::default(),
            budget_bytes,
        }
    }

    /// 当前用量。
    pub fn usage(&self) -> VramUsage {
        self.usage
    }

    /// 当前总用量（字节）。
    pub fn total(&self) -> usize {
        self.usage.total()
    }

    /// 预算（字节；0 表示不限制）。
    pub fn budget(&self) -> usize {
        self.budget_bytes
    }

    /// 设置预算（字节）。
    pub fn set_budget(&mut self, budget_bytes: usize) {
        self.budget_bytes = budget_bytes;
    }

    /// 设置某类别用量（字节）。
    pub fn set(&mut self, category: VramCategory, bytes: usize) {
        self.usage.set(category, bytes);
    }

    /// 是否超出预算（预算为 0 时不超限）。
    pub fn over_budget(&self) -> bool {
        self.budget_bytes > 0 && self.total() > self.budget_bytes
    }

    /// 预算使用率（0..；预算为 0 时为 0）。
    pub fn used_ratio(&self) -> f32 {
        if self.budget_bytes == 0 {
            0.0
        } else {
            self.total() as f32 / self.budget_bytes as f32
        }
    }
}

/// 外部（栅格/LOD/文字/预取）注入 HUD 的统计。
#[derive(Debug, Clone, PartialEq)]
pub struct HudInputs {
    /// 栅格可见/预取瓦片数。
    pub raster_tiles: usize,
    /// 栅格 draw call 数。
    pub raster_draw_calls: u32,
    /// 栅格 GPU 纹理估算字节数。
    pub raster_gpu_bytes: usize,
    /// 栅格 CPU 缓存字节数。
    pub raster_cpu_cache_bytes: usize,
    /// LOD 待绘制瓦片数。
    pub lod_tiles: usize,
    /// LOD 后台构建中瓦片数。
    pub lod_pending: usize,
    /// LOD 回退瓦片数。
    pub lod_fallbacks: usize,
    /// LOD 内存缓存字节数。
    pub lod_memory_bytes: usize,
    /// 字形图集字形数。
    pub glyph_count: usize,
    /// 字形图集占用字节数。
    pub glyph_atlas_bytes: usize,
    /// 字形图集使用率（0..=1）。
    pub glyph_used_ratio: f32,
    /// 额外显存（缓冲/纹理/图集/其他；与场景缓冲分开累计）。
    pub extra_vram: VramUsage,
    /// 显存预算字节数（0 使用默认 256 MiB）。
    pub vram_budget_bytes: usize,
    /// 后台预取队列统计。
    pub prefetch: PrefetchStats,
}

impl Default for HudInputs {
    fn default() -> Self {
        Self {
            raster_tiles: 0,
            raster_draw_calls: 0,
            raster_gpu_bytes: 0,
            raster_cpu_cache_bytes: 0,
            lod_tiles: 0,
            lod_pending: 0,
            lod_fallbacks: 0,
            lod_memory_bytes: 0,
            glyph_count: 0,
            glyph_atlas_bytes: 0,
            glyph_used_ratio: 0.0,
            extra_vram: VramUsage::default(),
            vram_budget_bytes: 0,
            prefetch: PrefetchStats::default(),
        }
    }
}

/// 性能 HUD 数据快照（纯数据，不依赖 GPU）。
#[derive(Debug, Clone, PartialEq)]
pub struct HudSnapshot {
    /// 渲染模式。
    pub mode: RenderMode,
    /// 当前是否空闲（按需模式无脏且无待处理资源）。
    pub idle: bool,
    /// 瞬时 FPS。
    pub fps_instant: f64,
    /// 滚动窗口平均 FPS。
    pub fps_average: f64,
    /// 窗口内最小 FPS。
    pub fps_min: f64,
    /// 窗口内最大 FPS。
    pub fps_max: f64,
    /// 本帧 CPU 提交耗时（毫秒）。
    pub frame_time_ms: f64,
    /// 与上一帧起始的间隔（毫秒）。
    pub frame_interval_ms: f64,
    /// 已渲染帧数（按需调度计数）。
    pub frames_rendered: u64,
    /// 已跳过（空闲）帧数（按需调度计数）。
    pub frames_skipped: u64,
    /// 已呈现帧数（画布累计）。
    pub frames_presented: u64,
    /// 最近一次渲染的脏原因。
    pub dirty_reasons: DirtyFlags,
    /// 场景批次数。
    pub batches: usize,
    /// 场景 draw call 数。
    pub draw_calls: u32,
    /// 场景图元计数。
    pub primitives: PrimitiveCounts,
    /// 栅格瓦片数。
    pub raster_tiles: usize,
    /// 栅格 draw call 数。
    pub raster_draw_calls: u32,
    /// 栅格 GPU 纹理字节数。
    pub raster_gpu_bytes: usize,
    /// 栅格 CPU 缓存字节数。
    pub raster_cpu_cache_bytes: usize,
    /// LOD 待绘制瓦片数。
    pub lod_tiles: usize,
    /// LOD 后台构建中瓦片数。
    pub lod_pending: usize,
    /// LOD 回退瓦片数。
    pub lod_fallbacks: usize,
    /// LOD 内存缓存字节数。
    pub lod_memory_bytes: usize,
    /// 字形图集字形数。
    pub glyph_count: usize,
    /// 字形图集占用字节数。
    pub glyph_atlas_bytes: usize,
    /// 字形图集使用率（0..=1）。
    pub glyph_used_ratio: f32,
    /// 显存估算（含场景缓冲与外部注入）。
    pub vram: VramUsage,
    /// 显存预算字节数。
    pub vram_budget_bytes: usize,
    /// 后台预取统计。
    pub prefetch: PrefetchStats,
    /// 当前降级动作。
    pub degrade: DegradeAction,
    /// 超预算帧数（累计）。
    pub over_budget_frames: u64,
    /// 降级次数（累计）。
    pub degrade_events: u64,
    /// 恢复次数（累计）。
    pub recover_events: u64,
    /// 目标帧间隔（毫秒）。
    pub target_frame_ms: f64,
    /// CPU 提交预算（毫秒）。
    pub cpu_budget_ms: f64,
}

impl Default for HudSnapshot {
    fn default() -> Self {
        Self {
            mode: RenderMode::OnDemand,
            idle: true,
            fps_instant: 0.0,
            fps_average: 0.0,
            fps_min: 0.0,
            fps_max: 0.0,
            frame_time_ms: 0.0,
            frame_interval_ms: 0.0,
            frames_rendered: 0,
            frames_skipped: 0,
            frames_presented: 0,
            dirty_reasons: DirtyFlags::EMPTY,
            batches: 0,
            draw_calls: 0,
            primitives: PrimitiveCounts::default(),
            raster_tiles: 0,
            raster_draw_calls: 0,
            raster_gpu_bytes: 0,
            raster_cpu_cache_bytes: 0,
            lod_tiles: 0,
            lod_pending: 0,
            lod_fallbacks: 0,
            lod_memory_bytes: 0,
            glyph_count: 0,
            glyph_atlas_bytes: 0,
            glyph_used_ratio: 0.0,
            vram: VramUsage::default(),
            vram_budget_bytes: DEFAULT_VRAM_BUDGET,
            prefetch: PrefetchStats::default(),
            degrade: DegradeAction::None,
            over_budget_frames: 0,
            degrade_events: 0,
            recover_events: 0,
            target_frame_ms: DEFAULT_TARGET_FRAME_MS,
            cpu_budget_ms: DEFAULT_CPU_BUDGET_MS,
        }
    }
}

impl HudSnapshot {
    /// 显存总用量（字节）。
    pub fn total_vram_bytes(&self) -> usize {
        self.vram.total()
    }

    /// 显存预算使用率（预算为 0 时为 0）。
    pub fn vram_used_ratio(&self) -> f32 {
        if self.vram_budget_bytes == 0 {
            0.0
        } else {
            self.vram.total() as f32 / self.vram_budget_bytes as f32
        }
    }

    /// 格式化多行 HUD 文本（每行一个指标组，等宽字体显示）。
    pub fn format_text(&self) -> String {
        let mode = match (self.mode, self.idle) {
            (RenderMode::OnDemand, true) => "按需 · 空闲",
            (RenderMode::OnDemand, false) => "按需 · 渲染中",
            (RenderMode::Continuous, _) => "连续",
        };
        let counts = &self.primitives;
        let vram = &self.vram;
        let lines = [
            format!("模式: {mode}"),
            format!(
                "FPS: {:.1} | 平均 {:.1} | 最小 {:.1} | 最大 {:.1}",
                self.fps_instant, self.fps_average, self.fps_min, self.fps_max
            ),
            format!(
                "帧时间: {:.2} ms | 间隔: {:.2} ms | 预算: {:.2} ms (CPU {:.2} ms)",
                self.frame_time_ms,
                self.frame_interval_ms,
                self.target_frame_ms,
                self.cpu_budget_ms
            ),
            format!(
                "帧数: 渲染 {} / 跳过 {} / 呈现 {} | 重绘原因: {}",
                self.frames_rendered,
                self.frames_skipped,
                self.frames_presented,
                self.dirty_reasons.label()
            ),
            format!(
                "批次: {} | draw calls: {} | 图元: 点 {} 线 {} 连接 {}/{} 面顶点 {}",
                self.batches,
                self.draw_calls,
                counts.points,
                counts.segments,
                counts.round_joins,
                counts.joins,
                counts.polygon_vertices
            ),
            format!(
                "栅格: 瓦片 {} | draw calls {} | GPU {} | CPU 缓存 {}",
                self.raster_tiles,
                self.raster_draw_calls,
                format_bytes(self.raster_gpu_bytes),
                format_bytes(self.raster_cpu_cache_bytes)
            ),
            format!(
                "LOD: 瓦片 {} | 待构建 {} | 回退 {} | 内存 {}",
                self.lod_tiles,
                self.lod_pending,
                self.lod_fallbacks,
                format_bytes(self.lod_memory_bytes)
            ),
            format!(
                "文字: 字形 {} | 图集 {} ({:.1}%)",
                self.glyph_count,
                format_bytes(self.glyph_atlas_bytes),
                self.glyph_used_ratio * 100.0
            ),
            format!(
                "显存: {} / {} ({:.1}%) | 缓冲 {} 纹理 {} 图集 {} 其他 {}",
                format_bytes(vram.total()),
                format_bytes(self.vram_budget_bytes),
                self.vram_used_ratio() * 100.0,
                format_bytes(vram.buffers_bytes),
                format_bytes(vram.textures_bytes),
                format_bytes(vram.glyph_atlas_bytes),
                format_bytes(vram.other_bytes)
            ),
            format!(
                "预取: 待处理 {} (执行 {}) | 提交 {} 完成 {} 丢弃 {} 拒绝 {} 取消 {}",
                self.prefetch.pending,
                self.prefetch.inflight,
                self.prefetch.submitted,
                self.prefetch.completed,
                self.prefetch.dropped,
                self.prefetch.rejected,
                self.prefetch.cancelled
            ),
            format!(
                "调度: {} | 超预算帧 {} | 降级 {} 次 / 恢复 {} 次",
                self.degrade.label(),
                self.over_budget_frames,
                self.degrade_events,
                self.recover_events
            ),
        ];
        lines.join("\n")
    }
}

/// 字节数格式化（B / KiB / MiB / GiB，保留 1~2 位小数）。
pub fn format_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.1} KiB", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else {
        format!("{:.2} GiB", value / (KIB * KIB * KIB))
    }
}
