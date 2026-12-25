//! 四叉树坐标：世界范围归一化到单位正方形，[`QuadKey`] 表示 `(层级, x, y)`，根范围 [`RootBounds`]。
//!
//! 坐标约定：`x` 向右为东、`y` 向下（与屏幕像素一致，对应世界坐标的 `y` 向下），瓦片 `(level, x, y)`
//! 覆盖世界范围 `[origin_x + x / 2^level * width, origin_y + y / 2^level * height]` 的相应子矩形；
//! `level = 0` 为覆盖整个数据集根范围的根瓦片。

use hgis_core::{HgisError, Result};
use hgis_geom::Extent;

use crate::camera::Camera;

/// 逻辑瓦片边长（像素）。
pub const DEFAULT_TILE_SIZE: f64 = 512.0;

/// 四叉树瓦片坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuadKey {
    /// 层级（0 为根）。
    pub level: u32,
    /// 列索引（0..2^level，自西向东）。
    pub x: u32,
    /// 行索引（0..2^level，自北向南）。
    pub y: u32,
}

impl QuadKey {
    /// 根瓦片。
    pub const ROOT: Self = Self {
        level: 0,
        x: 0,
        y: 0,
    };

    /// 构造并校验 `x, y < 2^level`（`level > 30` 报错）。
    pub fn new(level: u32, x: u32, y: u32) -> Result<Self> {
        let limit = 1u64 << level.min(31);
        if level > 30 || u64::from(x) >= limit || u64::from(y) >= limit {
            return Err(HgisError::InvalidInput(format!(
                "瓦片坐标非法: level={level}, x={x}, y={y}"
            )));
        }
        Ok(Self { level, x, y })
    }

    /// 第 `level` 层中同时包含 `(nx, ny)` 的祖先键（`level >= self.level`）。
    pub fn ancestor(&self, level: u32) -> Self {
        let level = level.min(self.level);
        let shift = self.level - level;
        Self {
            level,
            x: self.x >> shift,
            y: self.y >> shift,
        }
    }

    /// 父瓦片（根瓦片返回自身）。
    pub fn parent(&self) -> Self {
        self.ancestor(self.level.saturating_sub(1))
    }

    /// 四个子瓦片（按 左上、右上、左下、右下 顺序）。
    pub fn children(&self) -> Option<[Self; 4]> {
        if self.level >= 30 {
            return None;
        }
        let level = self.level + 1;
        let (x, y) = (self.x * 2, self.y * 2);
        Some([
            Self { level, x, y },
            Self { level, x: x + 1, y },
            Self { level, x, y: y + 1 },
            Self {
                level,
                x: x + 1,
                y: y + 1,
            },
        ])
    }

    /// 是否为 `other` 的祖先或自身。
    pub fn is_ancestor_of(&self, other: &Self) -> bool {
        other.level >= self.level && other.ancestor(self.level) == *self
    }
}

/// 根范围：世界外包矩形 + 瓦片原点/边长 + 基础缩放。
///
/// 根瓦片在缩放 `base_scale` 下恰好占 `tile_size` 像素；缩放 `scale` 时当前细节层级为
/// `clamp(log2(scale / base_scale), 0, max_level)` 四舍五入。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RootBounds {
    extent: Extent,
    tile_size: f64,
    max_level: u32,
}

impl RootBounds {
    /// 由世界范围构造根（边长按较大者归一化为正方形，根范围即该正方形）。
    pub fn new(extent: Extent, tile_size: f64, max_level: u32) -> Result<Self> {
        if !tile_size.is_finite() || tile_size <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "瓦片边长必须有限且 > 0，实际 {tile_size}"
            )));
        }
        let side = extent.width().max(extent.height());
        if !side.is_finite() || side <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "根范围边长必须有限且 > 0，实际 {side}"
            )));
        }
        let extent = Extent::new(
            extent.min_x,
            extent.min_y,
            extent.min_x + side,
            extent.min_y + side,
        )?;
        Ok(Self {
            extent,
            tile_size,
            max_level: max_level.min(30),
        })
    }

    /// 根范围（正方形）。
    pub fn extent(&self) -> Extent {
        self.extent
    }

    /// 瓦片边长（像素）。
    pub fn tile_size(&self) -> f64 {
        self.tile_size
    }

    /// 最大层级。
    pub fn max_level(&self) -> u32 {
        self.max_level
    }

    /// 根瓦片边长（世界单位）。
    pub fn side(&self) -> f64 {
        self.extent.width()
    }

    /// 根瓦片在像素上恰好占 `tile_size` 时的缩放（每世界单位像素数）。
    pub fn base_scale(&self) -> f64 {
        self.tile_size / self.side()
    }

    /// 第 `level` 层单个瓦片的世界边长。
    pub fn tile_side(&self, level: u32) -> f64 {
        self.side() / f64::from(1u32 << level.min(30))
    }

    /// 第 `level` 层每世界单位对应的像素数（`tile_size / tile_side`）。
    pub fn scale_for_level(&self, level: u32) -> f64 {
        self.tile_size / self.tile_side(level)
    }

    /// 缩放对应的细节层级（四舍五入到最近层级，钳制到 `0..=max_level`）。
    pub fn level_for_scale(&self, scale: f64) -> u32 {
        if !scale.is_finite() || scale <= 0.0 {
            return 0;
        }
        let ratio = scale / self.base_scale();
        if ratio <= 1.0 {
            return 0;
        }
        let level = ratio.log2().round();
        if !level.is_finite() || level <= 0.0 {
            return 0;
        }
        (level as u32).min(self.max_level)
    }

    /// 相机对应的细节层级（[`Camera::scale`]）。
    pub fn level_for_camera(&self, camera: &Camera) -> u32 {
        self.level_for_scale(camera.scale())
    }

    /// 瓦片的世界范围。
    pub fn tile_extent(&self, key: QuadKey) -> Extent {
        let side = self.tile_side(key.level);
        let min_x = self.extent.min_x + f64::from(key.x) * side;
        let min_y = self.extent.min_y + f64::from(key.y) * side;
        Extent::new(min_x, min_y, min_x + side, min_y + side).expect("瓦片范围有限且非退化")
    }

    /// 世界点所在的最深层瓦片（范围外的点钳制到边界）。
    pub fn key_for_point(&self, level: u32, world_x: f64, world_y: f64) -> QuadKey {
        let level = level.min(self.max_level);
        let n = (1u32 << level) as f64;
        let fx = ((world_x - self.extent.min_x) / self.side()).clamp(0.0, 1.0);
        let fy = ((world_y - self.extent.min_y) / self.side()).clamp(0.0, 1.0);
        let limit = (1u32 << level) - 1;
        QuadKey {
            level,
            x: ((fx * n).floor() as u32).min(limit),
            y: ((fy * n).floor() as u32).min(limit),
        }
    }

    /// 第 `level` 层中与 `range` 相交的全部瓦片键（按行优先顺序）。
    pub fn keys_intersecting(&self, level: u32, range: &Extent) -> Vec<QuadKey> {
        let level = level.min(self.max_level);
        let side = self.tile_side(level);
        let limit = (1u32 << level) - 1;
        let axis = |min: f64, max: f64, origin: f64| -> Option<(u32, u32)> {
            if max < origin || min > origin + self.side() {
                return None;
            }
            let lo = ((min - origin) / side).floor().max(0.0) as u32;
            let hi = ((max - origin) / side).floor().max(0.0) as u32;
            Some((lo.min(limit), hi.min(limit)))
        };
        let Some((x0, x1)) = axis(range.min_x, range.max_x, self.extent.min_x) else {
            return Vec::new();
        };
        let Some((y0, y1)) = axis(range.min_y, range.max_y, self.extent.min_y) else {
            return Vec::new();
        };
        let mut keys = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
        for y in y0..=y1 {
            for x in x0..=x1 {
                keys.push(QuadKey { level, x, y });
            }
        }
        keys
    }

    /// 归一化坐标：世界坐标 → 根范围内的 `[0, 1]^2`（用于磁盘缓存路径/键）。
    pub fn normalize(&self, coord: hgis_geom::Coord) -> [f64; 2] {
        [
            (coord.x - self.extent.min_x) / self.side(),
            (coord.y - self.extent.min_y) / self.side(),
        ]
    }
}

/// 四叉树（仅持有根范围；瓦片按需查询/构建）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadTree {
    root: RootBounds,
}

impl QuadTree {
    /// 由世界范围构造（边长取宽/高较大者）。
    pub fn new(extent: Extent, max_level: u32) -> Result<Self> {
        Ok(Self {
            root: RootBounds::new(extent, DEFAULT_TILE_SIZE, max_level)?,
        })
    }

    /// 由已定制的根范围构造。
    pub fn from_root(root: RootBounds) -> Self {
        Self { root }
    }

    /// 根范围。
    pub fn root(&self) -> &RootBounds {
        &self.root
    }
}
