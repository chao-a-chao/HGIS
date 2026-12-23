//! 二维坐标。

use serde::{Deserialize, Serialize};

/// 平面坐标（X 向东、Y 向北；单位由所属 CRS 决定）。
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Coord {
    pub x: f64,
    pub y: f64,
}

impl Coord {
    /// 构造坐标。
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// 两个分量是否均为有限数。
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// 平面欧氏距离（不做椭球校正）。
    pub fn distance(self, other: Coord) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx.hypot(dy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coord_basics() {
        let a = Coord::new(0.0, 0.0);
        let b = Coord::new(3.0, 4.0);
        assert!(a.is_finite());
        assert!((a.distance(b) - 5.0).abs() < 1e-12);
        assert!(!Coord::new(f64::NAN, 0.0).is_finite());
        assert!(!Coord::new(0.0, f64::INFINITY).is_finite());
    }
}
