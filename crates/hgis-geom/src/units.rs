//! 单位换算：长度、面积、角度。
//!
//! 换算系数以国际单位（米 / 平方米 / 弧度）为基准，采用精确或有理数定义。

use serde::{Deserialize, Serialize};

/// 长度单位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinearUnit {
    Millimeter,
    Centimeter,
    Meter,
    Kilometer,
    Inch,
    Foot,
    UsSurveyFoot,
    Yard,
    Mile,
    NauticalMile,
}

impl LinearUnit {
    /// 1 个该单位等于多少米。
    pub const fn meters_per_unit(self) -> f64 {
        match self {
            Self::Millimeter => 0.001,
            Self::Centimeter => 0.01,
            Self::Meter => 1.0,
            Self::Kilometer => 1000.0,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
            Self::UsSurveyFoot => 1200.0 / 3937.0,
            Self::Yard => 0.9144,
            Self::Mile => 1609.344,
            Self::NauticalMile => 1852.0,
        }
    }

    /// 该单位数值转为米。
    pub fn to_meters(self, value: f64) -> f64 {
        value * self.meters_per_unit()
    }

    /// 米转为该单位数值。
    pub fn from_meters(self, meters: f64) -> f64 {
        meters / self.meters_per_unit()
    }

    /// 在两种长度单位间换算。
    pub fn convert(self, value: f64, to: LinearUnit) -> f64 {
        to.from_meters(self.to_meters(value))
    }
}

/// 面积单位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AreaUnit {
    SquareMillimeter,
    SquareCentimeter,
    SquareMeter,
    Hectare,
    SquareKilometer,
    SquareInch,
    SquareFoot,
    SquareYard,
    Acre,
    SquareMile,
    /// 亩（1/15 公顷 = 2000/3 平方米）。
    Mu,
}

impl AreaUnit {
    /// 1 个该单位等于多少平方米。
    pub const fn square_meters_per_unit(self) -> f64 {
        match self {
            Self::SquareMillimeter => 0.000_001,
            Self::SquareCentimeter => 0.0001,
            Self::SquareMeter => 1.0,
            Self::Hectare => 10_000.0,
            Self::SquareKilometer => 1_000_000.0,
            Self::SquareInch => 0.000_645_16,
            Self::SquareFoot => 0.092_903_04,
            Self::SquareYard => 0.836_127_36,
            Self::Acre => 4_046.856_422_4,
            Self::SquareMile => 2_589_988.110_336,
            Self::Mu => 2000.0 / 3.0,
        }
    }

    /// 该单位数值转为平方米。
    pub fn to_square_meters(self, value: f64) -> f64 {
        value * self.square_meters_per_unit()
    }

    /// 平方米转为该单位数值。
    pub fn from_square_meters(self, square_meters: f64) -> f64 {
        square_meters / self.square_meters_per_unit()
    }

    /// 在两种面积单位间换算。
    pub fn convert(self, value: f64, to: AreaUnit) -> f64 {
        to.from_square_meters(self.to_square_meters(value))
    }
}

/// 角度单位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AngleUnit {
    Degree,
    Radian,
    Grad,
}

impl AngleUnit {
    /// 1 个该单位等于多少弧度。
    pub const fn radians_per_unit(self) -> f64 {
        match self {
            Self::Degree => std::f64::consts::PI / 180.0,
            Self::Radian => 1.0,
            Self::Grad => std::f64::consts::PI / 200.0,
        }
    }

    /// 该单位数值转为弧度。
    pub fn to_radians(self, value: f64) -> f64 {
        value * self.radians_per_unit()
    }

    /// 弧度转为该单位数值。
    pub fn from_radians(self, radians: f64) -> f64 {
        radians / self.radians_per_unit()
    }

    /// 在两种角度单位间换算。
    pub fn convert(self, value: f64, to: AngleUnit) -> f64 {
        to.from_radians(self.to_radians(value))
    }
}

/// 便捷函数：长度换算。
pub fn convert_length(value: f64, from: LinearUnit, to: LinearUnit) -> f64 {
    from.convert(value, to)
}

/// 便捷函数：面积换算。
pub fn convert_area(value: f64, from: AreaUnit, to: AreaUnit) -> f64 {
    from.convert(value, to)
}

/// 便捷函数：角度换算。
pub fn convert_angle(value: f64, from: AngleUnit, to: AngleUnit) -> f64 {
    from.convert(value, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() <= tol,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn linear_conversions() {
        assert_close(
            convert_length(1.0, LinearUnit::Kilometer, LinearUnit::Meter),
            1000.0,
            1e-12,
        );
        assert_close(
            convert_length(1.0, LinearUnit::Mile, LinearUnit::Foot),
            5280.0,
            1e-9,
        );
        assert_close(
            convert_length(1.0, LinearUnit::Foot, LinearUnit::Inch),
            12.0,
            1e-12,
        );
        // 美制测量英尺与国际英尺的差异
        let diff = convert_length(1.0, LinearUnit::UsSurveyFoot, LinearUnit::Foot);
        assert_close(diff, 1.000002, 1e-6);
        assert_close(
            convert_length(1.0, LinearUnit::NauticalMile, LinearUnit::Meter),
            1852.0,
            1e-12,
        );
        assert_close(
            convert_length(100.0, LinearUnit::Centimeter, LinearUnit::Meter),
            1.0,
            1e-12,
        );
        assert_close(
            convert_length(1.0, LinearUnit::Yard, LinearUnit::Meter),
            0.9144,
            1e-12,
        );
    }

    #[test]
    fn area_conversions() {
        assert_close(
            convert_area(1.0, AreaUnit::Hectare, AreaUnit::SquareMeter),
            10_000.0,
            1e-9,
        );
        assert_close(
            convert_area(1.0, AreaUnit::SquareKilometer, AreaUnit::Hectare),
            100.0,
            1e-12,
        );
        assert_close(
            convert_area(1.0, AreaUnit::Mu, AreaUnit::SquareMeter),
            2000.0 / 3.0,
            1e-9,
        );
        assert_close(
            convert_area(15.0, AreaUnit::Mu, AreaUnit::Hectare),
            1.0,
            1e-12,
        );
        assert_close(
            convert_area(1.0, AreaUnit::Acre, AreaUnit::SquareMeter),
            4_046.856_422_4,
            1e-6,
        );
        assert_close(
            convert_area(1.0, AreaUnit::SquareMile, AreaUnit::Acre),
            640.0,
            1e-9,
        );
    }

    #[test]
    fn angle_conversions() {
        assert_close(
            convert_angle(180.0, AngleUnit::Degree, AngleUnit::Radian),
            std::f64::consts::PI,
            1e-12,
        );
        assert_close(
            convert_angle(90.0, AngleUnit::Degree, AngleUnit::Grad),
            100.0,
            1e-12,
        );
        assert_close(
            convert_angle(200.0, AngleUnit::Grad, AngleUnit::Degree),
            180.0,
            1e-12,
        );
        assert_close(
            convert_angle(std::f64::consts::PI, AngleUnit::Radian, AngleUnit::Degree),
            180.0,
            1e-12,
        );
    }

    #[test]
    fn round_trip_conversions() {
        for unit in [
            LinearUnit::Millimeter,
            LinearUnit::Meter,
            LinearUnit::Foot,
            LinearUnit::Mile,
        ] {
            let back = unit.from_meters(unit.to_meters(123.456));
            assert_close(back, 123.456, 1e-9);
        }
    }
}
