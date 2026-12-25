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

    const LINEAR_UNITS: [LinearUnit; 10] = [
        LinearUnit::Millimeter,
        LinearUnit::Centimeter,
        LinearUnit::Meter,
        LinearUnit::Kilometer,
        LinearUnit::Inch,
        LinearUnit::Foot,
        LinearUnit::UsSurveyFoot,
        LinearUnit::Yard,
        LinearUnit::Mile,
        LinearUnit::NauticalMile,
    ];

    const AREA_UNITS: [AreaUnit; 11] = [
        AreaUnit::SquareMillimeter,
        AreaUnit::SquareCentimeter,
        AreaUnit::SquareMeter,
        AreaUnit::Hectare,
        AreaUnit::SquareKilometer,
        AreaUnit::SquareInch,
        AreaUnit::SquareFoot,
        AreaUnit::SquareYard,
        AreaUnit::Acre,
        AreaUnit::SquareMile,
        AreaUnit::Mu,
    ];

    const ANGLE_UNITS: [AngleUnit; 3] = [AngleUnit::Degree, AngleUnit::Radian, AngleUnit::Grad];

    /// 确定性 64 位线性同余发生器（与 geodesic 测试同一组常数），不依赖随机种子或外部库。
    struct Lcg(u64);

    impl Lcg {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }

        fn unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
        }

        fn range(&mut self, low: f64, high: f64) -> f64 {
            low + (high - low) * self.unit()
        }
    }

    /// 相对容差比较：`|actual - expected| <= 1e-12 * max(1, |expected|)`。
    /// 依据：一次乘除往返的 IEEE-754 舍入误差不超过约 2 ulp（~4.4e-16 相对），
    /// 1e-12 留出约 3 个数量级余量，同时足以发现系数抄错或方向颠倒。
    fn assert_rel_close(actual: f64, expected: f64, context: &str) {
        let tolerance = 1e-12 * expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{context}: expected {expected}, got {actual}（差 {}，容差 {tolerance}）",
            (actual - expected).abs()
        );
    }

    #[test]
    fn units_length_roundtrip_property_lcg() {
        let mut rng = Lcg::new(0x1E46_0010);
        let samples: Vec<f64> = [0.0, -0.0, 1.0, -1.0, 123.456, 1e-9, 1e9]
            .into_iter()
            .chain((0..16).map(|_| rng.range(-1e6, 1e6)))
            .collect();
        for value in &samples {
            for from in LINEAR_UNITS {
                let meters = from.to_meters(*value);
                assert_rel_close(
                    from.from_meters(meters),
                    *value,
                    &format!("{from:?} to/from meters"),
                );
                for to in LINEAR_UNITS {
                    let converted = convert_length(*value, from, to);
                    let back = convert_length(converted, to, from);
                    assert_rel_close(
                        back,
                        *value,
                        &format!("{value} {from:?} -> {to:?} -> {from:?}"),
                    );
                }
            }
        }
        // 精确系数抽查：国际英尺/美制测量英尺/海里
        assert_rel_close(
            convert_length(1.0, LinearUnit::UsSurveyFoot, LinearUnit::Meter),
            1200.0 / 3937.0,
            "美制测量英尺",
        );
        assert_rel_close(
            convert_length(1.0, LinearUnit::NauticalMile, LinearUnit::Meter),
            1852.0,
            "海里",
        );
    }

    #[test]
    fn units_area_roundtrip_property_lcg() {
        let mut rng = Lcg::new(0x1E46_0020);
        let samples: Vec<f64> = [0.0, 1.0, -1.0, 15.0, 1234.5, 1e-6, 1e8]
            .into_iter()
            .chain((0..16).map(|_| rng.range(-1e5, 1e5)))
            .collect();
        for value in &samples {
            for from in AREA_UNITS {
                let square_meters = from.to_square_meters(*value);
                assert_rel_close(
                    from.from_square_meters(square_meters),
                    *value,
                    &format!("{from:?} to/from square meters"),
                );
                for to in AREA_UNITS {
                    let converted = convert_area(*value, from, to);
                    let back = convert_area(converted, to, from);
                    assert_rel_close(
                        back,
                        *value,
                        &format!("{value} {from:?} -> {to:?} -> {from:?}"),
                    );
                }
            }
        }
        // 亩与公顷/平方米的精确关系
        assert_rel_close(
            convert_area(1.0, AreaUnit::Mu, AreaUnit::SquareMeter),
            2000.0 / 3.0,
            "亩",
        );
        assert_rel_close(
            convert_area(15.0, AreaUnit::Mu, AreaUnit::Hectare),
            1.0,
            "15 亩 = 1 公顷",
        );
        assert_rel_close(
            convert_area(1.0, AreaUnit::SquareMile, AreaUnit::Acre),
            640.0,
            "平方英里",
        );
    }

    /// 度分秒（度可带符号，分、秒非负）转为十进制度。
    fn dms_to_degrees(degrees: i32, minutes: u32, seconds: f64) -> f64 {
        let sign = if degrees < 0 { -1.0 } else { 1.0 };
        sign * (f64::from(degrees.unsigned_abs()) + f64::from(minutes) / 60.0 + seconds / 3600.0)
    }

    /// 十进制度分解为度分秒（度带符号，分、秒非负）。
    fn degrees_to_dms(degrees: f64) -> (i32, u32, f64) {
        let sign = if degrees < 0.0 { -1.0 } else { 1.0 };
        let total_seconds = degrees.abs() * 3600.0;
        let whole_degrees = (total_seconds / 3600.0).floor();
        let remainder = total_seconds - whole_degrees * 3600.0;
        let minutes = (remainder / 60.0).floor();
        let seconds = remainder - minutes * 60.0;
        ((sign * whole_degrees) as i32, minutes as u32, seconds)
    }

    #[test]
    fn units_angle_roundtrip_and_dms_property_lcg() {
        let mut rng = Lcg::new(0x1E46_0030);
        let samples: Vec<f64> = [0.0, 180.0, -180.0, 90.0, -90.0, 45.508_333_333_333_33]
            .into_iter()
            .chain((0..32).map(|_| rng.range(-180.0, 180.0)))
            .collect();
        for value in &samples {
            for from in ANGLE_UNITS {
                let radians = from.to_radians(*value);
                assert_rel_close(
                    from.from_radians(radians),
                    *value,
                    &format!("{from:?} to/from radians"),
                );
                for to in ANGLE_UNITS {
                    let converted = convert_angle(*value, from, to);
                    let back = convert_angle(converted, to, from);
                    assert_rel_close(
                        back,
                        *value,
                        &format!("{value} {from:?} -> {to:?} -> {from:?}"),
                    );
                }
            }
        }
        assert_rel_close(
            convert_angle(180.0, AngleUnit::Degree, AngleUnit::Radian),
            std::f64::consts::PI,
            "180° = π",
        );
        assert_rel_close(
            convert_angle(90.0, AngleUnit::Degree, AngleUnit::Grad),
            100.0,
            "90° = 100 gon",
        );
        assert_rel_close(
            convert_angle(200.0, AngleUnit::Grad, AngleUnit::Radian),
            std::f64::consts::PI,
            "200 gon = π",
        );

        // 度分秒固定样例：北京 116°23′29.2″ / 39°54′15.2″，西经 -73°59′8″
        assert_close(dms_to_degrees(116, 23, 29.2), 116.391_444_444_444_44, 1e-12);
        assert_close(dms_to_degrees(39, 54, 15.2), 39.904_222_222_222_22, 1e-12);
        assert_close(dms_to_degrees(-73, 59, 8.0), -73.985_555_555_555_55, 1e-12);
        let (d, m, sec) = degrees_to_dms(116.391_444_444_444_44);
        assert_eq!((d, m), (116, 23));
        assert_close(sec, 29.2, 1e-9);

        // 度分秒 → 度 → 弧度 → 度 → 度分秒 往返（容差 1e-10°，约 0.00036 角秒）
        for degrees in &samples {
            let (d, m, s) = degrees_to_dms(*degrees);
            assert!((0..60).contains(&m), "{degrees}: minutes = {m}");
            assert!((0.0..60.0).contains(&s), "{degrees}: seconds = {s}");
            let reconstructed = dms_to_degrees(d, m, s);
            assert_close(reconstructed, *degrees, 1e-10);
            let via_radians = convert_angle(
                convert_angle(reconstructed, AngleUnit::Degree, AngleUnit::Radian),
                AngleUnit::Radian,
                AngleUnit::Degree,
            );
            assert_close(via_radians, *degrees, 1e-10);
            let via_grad = convert_angle(
                convert_angle(via_radians, AngleUnit::Degree, AngleUnit::Grad),
                AngleUnit::Grad,
                AngleUnit::Degree,
            );
            assert_close(via_grad, *degrees, 1e-10);
            // 度分秒分解的符号跟随度，且西经/南纬为负
            assert_eq!(d < 0, *degrees < -1e-12, "{degrees}: 度符号错误");
            if *degrees < -1e-12 {
                assert!(dms_to_degrees(d, m, s) < 0.0);
            }
        }
    }

    #[test]
    fn units_invalid_inputs_and_factors_are_finite() {
        // 所有换算系数必须为有限正数（避免除零/负系数导致方向颠倒）
        for unit in LINEAR_UNITS {
            let factor = unit.meters_per_unit();
            assert!(factor.is_finite() && factor > 0.0, "{unit:?}: {factor}");
        }
        for unit in AREA_UNITS {
            let factor = unit.square_meters_per_unit();
            assert!(factor.is_finite() && factor > 0.0, "{unit:?}: {factor}");
        }
        for unit in ANGLE_UNITS {
            let factor = unit.radians_per_unit();
            assert!(factor.is_finite() && factor > 0.0, "{unit:?}: {factor}");
        }

        // 非有限输入：NaN 传播为 NaN，±Inf 保持符号且不 panic
        for unit in LINEAR_UNITS {
            assert!(unit.to_meters(f64::NAN).is_nan());
            assert!(unit.from_meters(f64::NAN).is_nan());
            assert_eq!(unit.to_meters(f64::INFINITY), f64::INFINITY);
            assert_eq!(unit.to_meters(f64::NEG_INFINITY), f64::NEG_INFINITY);
            assert_eq!(unit.from_meters(f64::INFINITY), f64::INFINITY);
            assert_eq!(unit.from_meters(f64::NEG_INFINITY), f64::NEG_INFINITY);
            for other in LINEAR_UNITS {
                assert!(convert_length(f64::NAN, unit, other).is_nan());
                assert_eq!(convert_length(f64::INFINITY, unit, other), f64::INFINITY);
                assert_eq!(
                    convert_length(f64::NEG_INFINITY, unit, other),
                    f64::NEG_INFINITY
                );
            }
        }
        for unit in AREA_UNITS {
            assert!(unit.to_square_meters(f64::NAN).is_nan());
            assert!(unit.from_square_meters(f64::NAN).is_nan());
            assert_eq!(unit.to_square_meters(f64::INFINITY), f64::INFINITY);
            assert_eq!(
                unit.from_square_meters(f64::NEG_INFINITY),
                f64::NEG_INFINITY
            );
            for other in AREA_UNITS {
                assert!(convert_area(f64::NAN, unit, other).is_nan());
                assert_eq!(convert_area(f64::INFINITY, unit, other), f64::INFINITY);
                assert_eq!(
                    convert_area(f64::NEG_INFINITY, unit, other),
                    f64::NEG_INFINITY
                );
            }
        }
        for unit in ANGLE_UNITS {
            assert!(unit.to_radians(f64::NAN).is_nan());
            assert!(unit.from_radians(f64::NAN).is_nan());
            assert_eq!(unit.to_radians(f64::INFINITY), f64::INFINITY);
            assert_eq!(unit.from_radians(f64::NEG_INFINITY), f64::NEG_INFINITY);
            for other in ANGLE_UNITS {
                assert!(convert_angle(f64::NAN, unit, other).is_nan());
                assert_eq!(convert_angle(f64::INFINITY, unit, other), f64::INFINITY);
                assert_eq!(
                    convert_angle(f64::NEG_INFINITY, unit, other),
                    f64::NEG_INFINITY
                );
            }
        }

        // 极端量级：溢出为 ±Inf 而不 panic，极小正数保持非负，零值精确保持
        assert_eq!(
            convert_length(f64::MAX, LinearUnit::Kilometer, LinearUnit::Meter),
            f64::INFINITY
        );
        assert_eq!(
            convert_length(f64::MIN, LinearUnit::Kilometer, LinearUnit::Meter),
            f64::NEG_INFINITY
        );
        assert!(convert_length(f64::MIN_POSITIVE, LinearUnit::Meter, LinearUnit::Millimeter) > 0.0);
        for unit in LINEAR_UNITS {
            assert_eq!(unit.to_meters(0.0), 0.0);
            assert_eq!(unit.from_meters(0.0), 0.0);
            assert_eq!(unit.to_meters(-0.0).to_bits(), (-0.0_f64).to_bits());
            // 负值按线性换算，符号保持
            assert!(unit.to_meters(-2.5) < 0.0);
            assert!(unit.from_meters(-2.5) < 0.0);
        }
        for unit in AREA_UNITS {
            assert_eq!(unit.to_square_meters(0.0), 0.0);
            assert_eq!(unit.from_square_meters(0.0), 0.0);
            assert!(unit.to_square_meters(-2.5) < 0.0);
            assert!(unit.from_square_meters(-2.5) < 0.0);
        }
        for unit in ANGLE_UNITS {
            assert_eq!(unit.to_radians(0.0), 0.0);
            assert_eq!(unit.from_radians(0.0), 0.0);
            assert!(unit.to_radians(-2.5) < 0.0);
            assert!(unit.from_radians(-2.5) < 0.0);
        }
        // 单位与自身换算恒等（米为基准系数 1.0，位级相等；其余单位在常规量级满足相对容差）
        for unit in LINEAR_UNITS {
            assert_rel_close(
                convert_length(123_456.789, unit, unit),
                123_456.789,
                &format!("{unit:?} 自身换算"),
            );
        }
        for unit in AREA_UNITS {
            assert_rel_close(
                convert_area(123_456.789, unit, unit),
                123_456.789,
                &format!("{unit:?} 自身换算"),
            );
        }
        for unit in ANGLE_UNITS {
            assert_rel_close(
                convert_angle(123_456.789, unit, unit),
                123_456.789,
                &format!("{unit:?} 自身换算"),
            );
        }
        assert_eq!(
            convert_length(f64::MAX, LinearUnit::Meter, LinearUnit::Meter),
            f64::MAX
        );
        assert_eq!(
            convert_area(f64::MAX, AreaUnit::SquareMeter, AreaUnit::SquareMeter),
            f64::MAX
        );
        assert_eq!(
            convert_angle(f64::MAX, AngleUnit::Radian, AngleUnit::Radian),
            f64::MAX
        );
    }
}
