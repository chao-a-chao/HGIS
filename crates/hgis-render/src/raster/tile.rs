//! 栅格瓦片：波段组合、样本归一化为 RGBA8 瓦片图像、缓存键与按字节计费的 LRU 缓存。

use std::collections::HashMap;
use std::sync::Arc;

use hgis_core::{HgisError, Result};
use hgis_data::RasterTile;

use super::stretch::ValueRange;
use crate::scene::LayerId;

/// 波段组合（T0035/T1016）：决定瓦片归一化时取哪些波段、着色器如何上色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BandCombination {
    /// 单波段：取从 0 起第 `band` 个波段，经拉伸 LUT 上色。
    Single(u16),
    /// RGB 真彩色/多波段合成：三个波段分别写入 R/G/B，按值域归一化后直通输出。
    Rgb {
        /// 红色通道波段下标。
        red: u16,
        /// 绿色通道波段下标。
        green: u16,
        /// 蓝色通道波段下标。
        blue: u16,
    },
}

impl BandCombination {
    /// 取到的三个波段下标（单波段复制为三份）。
    pub fn bands(&self) -> [u16; 3] {
        match self {
            Self::Single(band) => [*band, *band, *band],
            Self::Rgb { red, green, blue } => [*red, *green, *blue],
        }
    }

    /// 是否 RGB 直通模式（着色器按 `mode = 1` 处理）。
    pub fn is_rgb(&self) -> bool {
        matches!(self, Self::Rgb { .. })
    }

    /// 校验波段下标均小于 `available`（源波段数）。
    pub fn validate(&self, available: u16) -> Result<()> {
        let [red, green, blue] = self.bands();
        if red >= available || green >= available || blue >= available {
            return Err(HgisError::InvalidInput(format!(
                "波段组合 {self:?} 超出源波段数 {available}"
            )));
        }
        Ok(())
    }
}

/// 归一化后的瓦片图像（GPU 纹理的 CPU 侧镜像）。
///
/// `rgba` 行优先、每像素 4 字节：RGB 为波段样本按 [`ValueRange`] 归一化后的字节（0..=255），
/// A 为有效掩膜（255 = 有效，0 = NoData 或非有限值，着色时透明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileImage {
    /// 瓦片宽（像素）。
    pub width: u32,
    /// 瓦片高（像素）。
    pub height: u32,
    /// RGBA8 像素（`width × height × 4` 字节）。
    pub rgba: Vec<u8>,
}

impl TileImage {
    /// 从读取结果归一化：任一取用波段为 NoData 或非有限值 → 透明；其余按 `range` 线性归一化。
    pub fn from_raster_tile(
        tile: &RasterTile,
        bands: BandCombination,
        range: ValueRange,
    ) -> Result<Self> {
        bands.validate(tile.bands)?;
        Self::from_raster_tile_ranges(tile, bands.bands(), [range; 3])
    }

    /// 多波段 RGB 归一化：R/G/B 波段可分别使用不同值域（真彩色/多波段合成），
    /// 任一取用波段为 NoData 或非有限值时该像元透明。
    pub fn from_raster_tile_ranges(
        tile: &RasterTile,
        bands: [u16; 3],
        ranges: [ValueRange; 3],
    ) -> Result<Self> {
        if let Some(&band) = bands.iter().find(|&&band| band >= tile.bands) {
            return Err(HgisError::InvalidInput(format!(
                "波段组合 {bands:?} 超出源波段数 {}（波段 {band} 越界）",
                tile.bands
            )));
        }
        for range in &ranges {
            ValueRange::new(range.min, range.max)?;
        }
        let [red_band, green_band, blue_band] = bands;
        let [red_range, green_range, blue_range] = ranges;
        let (width, height) = (tile.width, tile.height);
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        if width == 0 || height == 0 {
            return Ok(Self {
                width,
                height,
                rgba,
            });
        }
        for y in 0..height {
            for x in 0..width {
                let base = ((y as usize * width as usize) + x as usize) * 4;
                let (Some(red), Some(green), Some(blue)) = (
                    tile.masked_value(red_band, x, y),
                    tile.masked_value(green_band, x, y),
                    tile.masked_value(blue_band, x, y),
                ) else {
                    continue;
                };
                if !red.is_finite() || !green.is_finite() || !blue.is_finite() {
                    continue;
                }
                rgba[base] = normalized_byte(red_range, red);
                rgba[base + 1] = normalized_byte(green_range, green);
                rgba[base + 2] = normalized_byte(blue_range, blue);
                rgba[base + 3] = 255;
            }
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// 估算字节数（LRU 计费）。
    pub fn bytes(&self) -> usize {
        self.rgba.len()
    }

    /// 是否为空图像（宽或高为 0）。
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// 读取像素（越界返回 `None`）。
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let base = ((y as usize * self.width as usize) + x as usize) * 4;
        Some([
            self.rgba[base],
            self.rgba[base + 1],
            self.rgba[base + 2],
            self.rgba[base + 3],
        ])
    }
}

fn normalized_byte(range: ValueRange, value: f64) -> u8 {
    (range.normalize(value) * 255.0).round() as u8
}

/// 瓦片缓存键：图层 + 层级下标 + 瓦片列/行（按该层级的像素网格划分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RasterTileKey {
    /// 图层 ID。
    pub layer_id: LayerId,
    /// 层级下标（0 = 基础层）。
    pub level: usize,
    /// 瓦片列（`0..cols`）。
    pub x: u32,
    /// 瓦片行（`0..rows`）。
    pub y: u32,
}

impl RasterTileKey {
    /// 构造缓存键。
    pub fn new(layer_id: LayerId, level: usize, x: u32, y: u32) -> Self {
        Self {
            layer_id,
            level,
            x,
            y,
        }
    }
}

#[derive(Debug, Clone)]
struct LruEntry {
    image: Arc<TileImage>,
    bytes: usize,
    last_used: u64,
}

/// 归一化瓦片的按字节计费 LRU 缓存。
///
/// `get` 命中刷新使用序号；`insert` 超出预算时淘汰最久未使用的条目；单条超过预算时拒绝缓存
/// （仍返回数据给调用方，不缓存）。
#[derive(Debug)]
pub struct TileImageLru {
    entries: HashMap<RasterTileKey, LruEntry>,
    budget_bytes: usize,
    used_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl TileImageLru {
    /// 新建空缓存（`budget_bytes` 为 0 时不缓存任何条目）。
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            budget_bytes,
            used_bytes: 0,
            tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// 字节预算。
    pub fn budget(&self) -> usize {
        self.budget_bytes
    }

    /// 已用字节数。
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// 条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 命中次数。
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// 未命中次数。
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// 淘汰次数。
    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    /// 查询条目（命中刷新最近使用序号）。
    pub fn get(&mut self, key: RasterTileKey) -> Option<Arc<TileImage>> {
        self.tick += 1;
        match self.entries.get_mut(&key) {
            Some(entry) => {
                entry.last_used = self.tick;
                self.hits += 1;
                Some(Arc::clone(&entry.image))
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// 只读查询（不刷新使用序号、不计命中统计）。
    pub fn peek(&self, key: RasterTileKey) -> Option<&Arc<TileImage>> {
        self.entries.get(&key).map(|entry| &entry.image)
    }

    /// 插入条目；返回是否被缓存（单条超过预算或预算为 0 时拒绝）。
    pub fn insert(&mut self, key: RasterTileKey, image: Arc<TileImage>) -> bool {
        let bytes = image.bytes();
        if bytes > self.budget_bytes {
            return false;
        }
        if let Some(existing) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(existing.bytes);
        }
        while self.used_bytes + bytes > self.budget_bytes {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
                self.evictions += 1;
            }
        }
        self.tick += 1;
        self.entries.insert(
            key,
            LruEntry {
                image,
                bytes,
                last_used: self.tick,
            },
        );
        self.used_bytes += bytes;
        true
    }

    /// 移除某图层的全部条目（波段组合/值域/数据版本变化时失效）。
    pub fn remove_layer(&mut self, layer_id: LayerId) {
        let keys: Vec<RasterTileKey> = self
            .entries
            .keys()
            .filter(|key| key.layer_id == layer_id)
            .copied()
            .collect();
        for key in keys {
            if let Some(removed) = self.entries.remove(&key) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    /// 清空全部条目（保留命中/未命中/淘汰统计）。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }
}
