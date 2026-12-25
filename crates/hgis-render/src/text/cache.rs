//! 字形缓存（T0036）：协调 [`GlyphRasterizer`]（swash 光栅化 + SDF）与 [`GlyphAtlas`]
//! （SDF 图集），按 `GlyphKey` 缓存字形条目；空字形（空格等）单独记录不入图集。
//!
//! 帧固定：`begin_frame`/`end_frame` 支持嵌套（`GlyphCache` 维护深度），帧内已确保的字形
//! 不会被同帧后续插入淘汰；`TextRenderer::prepare` 在确保字形期间自动固定。

use std::collections::HashSet;

use cosmic_text::FontSystem;

use hgis_core::Result;

use super::atlas::{AtlasConfig, AtlasStats, GlyphAtlas, GlyphKey, GlyphSlot};
use super::raster::{DEFAULT_BASE_SIZE, GlyphRasterizer};
use super::sdf::DEFAULT_SPREAD;

/// 单个字形的缓存条目（图集条目或空字形）。
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphEntry {
    /// 字形键。
    pub key: GlyphKey,
    /// 归一化纹理坐标 `[u0, v0, u1, v1]`（空字形为全 0）。
    pub uv: [f32; 4],
    /// SDF 位图宽（像素，含外扩；空字形为 0）。
    pub width: u32,
    /// SDF 位图高（像素，含外扩；空字形为 0）。
    pub height: u32,
    /// 位图左边缘相对笔尖的 x 偏移（基础字号像素，已含外扩）。
    pub left: i32,
    /// 位图上边缘相对基线的 y 偏移（基础字号像素，向上为正，已含外扩）。
    pub top: i32,
    /// SDF 外扩（基础字号像素）。
    pub spread: f32,
    /// 是否空字形（空格/零宽字符，不绘制）。
    pub is_empty: bool,
}

impl GlyphEntry {
    /// 空字形条目。
    pub fn empty(key: GlyphKey, spread: f32) -> Self {
        Self {
            key,
            uv: [0.0; 4],
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            spread,
            is_empty: true,
        }
    }

    fn from_slot(slot: GlyphSlot) -> Self {
        Self {
            key: slot.key,
            uv: slot.uv,
            width: slot.width,
            height: slot.height,
            left: slot.left,
            top: slot.top,
            spread: slot.spread,
            is_empty: false,
        }
    }
}

/// 缓存统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// 命中次数（图集命中或空字形命中）。
    pub hits: u64,
    /// 未命中次数（需光栅化）。
    pub misses: u64,
    /// 实际调用 swash 光栅化的次数。
    pub rasterized: u64,
    /// 空字形数量。
    pub empty_glyphs: usize,
    /// 图集累计淘汰次数。
    pub evictions: u64,
    /// 图集累计压缩次数。
    pub repacks: u64,
}

/// 字形缓存：SDF 光栅化 + 图集 + 空字形表。
pub struct GlyphCache {
    rasterizer: GlyphRasterizer,
    atlas: GlyphAtlas,
    empty: HashSet<GlyphKey>,
    stats: CacheStats,
    frame_depth: u32,
}

impl std::fmt::Debug for GlyphCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphCache")
            .field("base_size", &self.rasterizer.base_size())
            .field("spread", &self.rasterizer.spread())
            .field("atlas", &self.atlas)
            .field("empty", &self.empty.len())
            .finish()
    }
}

impl GlyphCache {
    /// 按图集配置、SDF 基础字号与外扩新建缓存。
    pub fn new(atlas_config: AtlasConfig, base_size: f32, spread: f32) -> Result<Self> {
        let rasterizer = GlyphRasterizer::new(base_size, spread)?;
        let atlas = GlyphAtlas::new(atlas_config)?;
        Ok(Self {
            rasterizer,
            atlas,
            empty: HashSet::new(),
            stats: CacheStats::default(),
            frame_depth: 0,
        })
    }

    /// 默认配置（1024×1024 图集、48px 基础字号、4px 外扩）。
    pub fn with_defaults() -> Result<Self> {
        Self::new(AtlasConfig::default(), DEFAULT_BASE_SIZE, DEFAULT_SPREAD)
    }

    /// SDF 基础光栅字号（像素）。
    pub fn base_size(&self) -> f32 {
        self.rasterizer.base_size()
    }

    /// SDF 边缘外扩（像素）。
    pub fn spread(&self) -> f32 {
        self.rasterizer.spread()
    }

    /// 图集只读访问。
    pub fn atlas(&self) -> &GlyphAtlas {
        &self.atlas
    }

    /// 缓存统计（合并图集当前淘汰/压缩计数）。
    pub fn stats(&self) -> CacheStats {
        let mut stats = self.stats.clone();
        let atlas_stats: &AtlasStats = self.atlas.stats();
        stats.evictions = atlas_stats.evictions;
        stats.repacks = atlas_stats.repacks;
        stats.empty_glyphs = self.empty.len();
        stats
    }

    /// 开始一帧（支持嵌套；最外层开始时固定当前图集内容）。
    pub fn begin_frame(&mut self) {
        if self.frame_depth == 0 {
            self.atlas.begin_frame();
        }
        self.frame_depth += 1;
    }

    /// 结束一帧（最外层结束时解除固定）。
    pub fn end_frame(&mut self) {
        if self.frame_depth == 0 {
            return;
        }
        self.frame_depth -= 1;
        if self.frame_depth == 0 {
            self.atlas.end_frame();
        }
    }

    /// 清空缓存（图集、空字形表与统计）。
    pub fn clear(&mut self) {
        self.atlas.clear();
        self.empty.clear();
        self.stats = CacheStats::default();
    }

    /// 确保字形已缓存：命中图集/空字形表直接返回；否则用 swash 光栅化并生成 SDF 插入图集。
    ///
    /// 空字形（空格等）不占图集，返回 `is_empty = true` 的条目。
    pub fn ensure(&mut self, font_system: &FontSystem, key: GlyphKey) -> Result<GlyphEntry> {
        if let Some(slot) = self.atlas.get(&key) {
            self.stats.hits += 1;
            return Ok(GlyphEntry::from_slot(slot));
        }
        if self.empty.contains(&key) {
            self.stats.hits += 1;
            return Ok(GlyphEntry::empty(key, self.rasterizer.spread()));
        }
        self.stats.misses += 1;
        let rasterized = self
            .rasterizer
            .rasterize(font_system, key.font_id, key.glyph_id)?;
        self.stats.rasterized += 1;
        if rasterized.is_empty {
            self.empty.insert(key);
            return Ok(GlyphEntry::empty(key, self.rasterizer.spread()));
        }
        let slot = self
            .atlas
            .insert(key, &rasterized.sdf, rasterized.left, rasterized.top)?;
        Ok(GlyphEntry::from_slot(slot))
    }

    /// 仅查询缓存（不触发光栅化）；命中会更新 LRU。
    pub fn get(&mut self, key: &GlyphKey) -> Option<GlyphEntry> {
        if let Some(slot) = self.atlas.get(key) {
            self.stats.hits += 1;
            return Some(GlyphEntry::from_slot(slot));
        }
        if self.empty.contains(key) {
            self.stats.hits += 1;
            return Some(GlyphEntry::empty(*key, self.rasterizer.spread()));
        }
        self.stats.misses += 1;
        None
    }
}
