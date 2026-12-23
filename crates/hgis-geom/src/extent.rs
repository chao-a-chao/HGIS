//! 外包矩形（Extent）。

use serde::{Deserialize, Serialize};

use crate::coord::Coord;
use crate::error::{GeomError, Result};

/// 轴对齐外包矩形。不变量：`min_x <= max_x` 且 `min_y <= max_y`，四值均有限。
///
/// 空几何没有范围，相关 API 返回 `Option<Extent>`；需要累加时用 [`Extent::expand_to_include`]。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Extent {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Extent {
    /// 由四至构造并校验（要求有限且 min <= max）。
    pub fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Result<Self> {
        if ![min_x, min_y, max_x, max_y].iter().all(|v| v.is_finite()) {
            return Err(GeomError::InvalidExtent("范围包含非有限数值".to_string()));
        }
        if min_x > max_x || min_y > max_y {
            return Err(GeomError::InvalidExtent(format!(
                "范围下限大于上限: ({min_x}, {min_y}) - ({max_x}, {max_y})"
            )));
        }
        Ok(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    /// 由单个点构造退化范围。
    pub fn from_point(coord: Coord) -> Result<Self> {
        Self::new(coord.x, coord.y, coord.x, coord.y)
    }

    /// 由点集构造范围；忽略非有限坐标，全部无效时返回 `None`。
    pub fn from_points<I>(points: I) -> Option<Self>
    where
        I: IntoIterator<Item = Coord>,
    {
        let mut iter = points.into_iter().filter(|coord| coord.is_finite());
        let first = iter.next()?;
        let mut extent = Self {
            min_x: first.x,
            min_y: first.y,
            max_x: first.x,
            max_y: first.y,
        };
        for coord in iter {
            extent.expand_to_include(coord);
        }
        Some(extent)
    }

    /// 扩展范围以包含给定点（非有限坐标忽略）。
    pub fn expand_to_include(&mut self, coord: Coord) {
        if !coord.is_finite() {
            return;
        }
        self.min_x = self.min_x.min(coord.x);
        self.min_y = self.min_y.min(coord.y);
        self.max_x = self.max_x.max(coord.x);
        self.max_y = self.max_y.max(coord.y);
    }

    /// 宽度（X 方向跨度）。
    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    /// 高度（Y 方向跨度）。
    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    /// 面积（宽 × 高；平面单位平方）。
    pub fn area(&self) -> f64 {
        self.width() * self.height()
    }

    /// 中心点。
    pub fn center(&self) -> Coord {
        Coord::new(
            (self.min_x + self.max_x) / 2.0,
            (self.min_y + self.max_y) / 2.0,
        )
    }

    /// 点是否落在范围内（含边界）。
    pub fn contains(&self, coord: Coord) -> bool {
        coord.is_finite()
            && coord.x >= self.min_x
            && coord.x <= self.max_x
            && coord.y >= self.min_y
            && coord.y <= self.max_y
    }

    /// 另一范围是否完全落在本范围内（含边界）。
    pub fn contains_extent(&self, other: &Extent) -> bool {
        other.min_x >= self.min_x
            && other.max_x <= self.max_x
            && other.min_y >= self.min_y
            && other.max_y <= self.max_y
    }

    /// 两范围是否相交（含边界接触）。
    pub fn intersects(&self, other: &Extent) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }

    /// 合并两个范围。
    pub fn union(&self, other: &Extent) -> Extent {
        Extent {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    /// 与另一范围求交；不相交时返回 `None`。
    pub fn intersection(&self, other: &Extent) -> Option<Extent> {
        if !self.intersects(other) {
            return None;
        }
        Some(Extent {
            min_x: self.min_x.max(other.min_x),
            min_y: self.min_y.max(other.min_y),
            max_x: self.max_x.min(other.max_x),
            max_y: self.max_y.min(other.max_y),
        })
    }

    /// 四至数组 `[min_x, min_y, max_x, max_y]`。
    pub fn to_array(&self) -> [f64; 4] {
        [self.min_x, self.min_y, self.max_x, self.max_y]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extent_new_validates() {
        let extent = Extent::new(0.0, 0.0, 10.0, 5.0).unwrap();
        assert_eq!(extent.width(), 10.0);
        assert_eq!(extent.height(), 5.0);
        assert_eq!(extent.area(), 50.0);
        assert_eq!(extent.center(), Coord::new(5.0, 2.5));

        assert!(Extent::new(1.0, 0.0, 0.0, 1.0).is_err());
        assert!(Extent::new(f64::NAN, 0.0, 1.0, 1.0).is_err());
        assert!(Extent::new(0.0, 0.0, f64::INFINITY, 1.0).is_err());
    }

    #[test]
    fn extent_from_points_ignores_non_finite() {
        let extent = Extent::from_points([
            Coord::new(f64::NAN, 1.0),
            Coord::new(2.0, 3.0),
            Coord::new(-1.0, 4.0),
        ])
        .unwrap();
        assert_eq!(extent.to_array(), [-1.0, 3.0, 2.0, 4.0]);
        assert!(Extent::from_points([Coord::new(f64::NAN, f64::NAN)]).is_none());
        assert!(Extent::from_points(std::iter::empty()).is_none());
    }

    #[test]
    fn extent_predicates_and_ops() {
        let a = Extent::new(0.0, 0.0, 10.0, 10.0).unwrap();
        let b = Extent::new(5.0, 5.0, 15.0, 15.0).unwrap();
        let c = Extent::new(20.0, 20.0, 30.0, 30.0).unwrap();

        assert!(a.intersects(&b));
        assert!(!a.intersects(&c));
        assert_eq!(
            a.intersection(&b).unwrap().to_array(),
            [5.0, 5.0, 10.0, 10.0]
        );
        assert!(a.intersection(&c).is_none());
        assert_eq!(a.union(&c).to_array(), [0.0, 0.0, 30.0, 30.0]);
        assert!(a.contains(Coord::new(10.0, 10.0)));
        assert!(!a.contains(Coord::new(10.1, 10.0)));
        assert!(a.contains_extent(&Extent::new(1.0, 1.0, 2.0, 2.0).unwrap()));
        assert!(!a.contains_extent(&b));
    }
}
