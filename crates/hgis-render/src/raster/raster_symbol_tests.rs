//! 栅格符号（T1016）CPU 单元测试：样本统计/NoData、五种拉伸、分类、唯一值、RGB、色带 LUT 与 serde。

use hgis_data::{RasterData, RasterDataType, RasterTile};

use super::RasterStyle;
use super::raster_symbol::{
    ClassificationMethod, ClassificationSpec, RasterHistogram, RasterSampleStats, RasterSymbolSpec,
    ResolvedRasterSymbol, RgbMapping, StretchMethod, UniqueValueEntry, UniqueValuesSpec,
};
use super::stretch::{ColorRamp, RampStop, Stretch, StretchLut, ValueRange};
use super::tile::{BandCombination, TileImage};

fn approx(actual: f64, expected: f64, tolerance: f64) -> bool {
    (actual - expected).abs() <= tolerance
}

fn flat_color(red: f32, green: f32, blue: f32) -> [f32; 4] {
    [red, green, blue, 1.0]
}

fn stats_0_to_100() -> RasterSampleStats {
    let samples: Vec<f64> = (0..=100).map(f64::from).collect();
    RasterSampleStats::from_samples(&samples, None).expect("0..=100 统计")
}

#[test]
fn raster_symbol_sample_stats_exclude_nodata_and_histogram() {
    let samples = [
        0.0,
        10.0,
        20.0,
        30.0,
        40.0,
        -9999.0,
        -9999.0,
        f64::NAN,
        f64::INFINITY,
    ];
    let stats = RasterSampleStats::from_samples(&samples, Some(-9999.0)).expect("统计");
    assert_eq!(stats.valid_count, 5, "NoData/非有限值不参与有效计数");
    assert_eq!(stats.nodata_count, 4, "两个 NoData、NaN、Inf 被忽略");
    assert!(approx(stats.min, 0.0, 1e-12), "NoData 不参与最小值");
    assert!(approx(stats.max, 40.0, 1e-12), "NoData 不参与最大值");
    assert!(approx(stats.mean, 20.0, 1e-12));
    assert!(approx(stats.std_dev, 200.0f64.sqrt(), 1e-12));
    assert_eq!(stats.histogram.total(), 5, "直方图不含 NoData");
    assert_eq!(stats.histogram.bin_count(), 256);
    assert!(approx(stats.quantile(0.0), 0.0, 1e-12));
    assert!(approx(stats.quantile(1.0), 40.0, 1e-12));
    assert!(
        approx(stats.quantile(0.5), 20.0, 0.2),
        "中位数落在 20 附近，实际 {}",
        stats.quantile(0.5)
    );
    assert!(RasterSampleStats::from_samples(&[-9999.0, f64::NAN], Some(-9999.0)).is_err());
    assert!(RasterHistogram::from_samples(&[], None).is_err());

    // 直接从计数构建直方图：4 箱各 10 个值，范围 0..=100
    let histogram = RasterHistogram::from_counts(0.0, 100.0, vec![10, 10, 10, 10]).expect("直方图");
    assert_eq!(histogram.total(), 40);
    assert_eq!(histogram.cdf(), vec![0.25, 0.5, 0.75, 1.0]);
    assert!(approx(histogram.quantile(0.1), 10.0, 1e-9));
    assert!(approx(histogram.quantile(0.25), 25.0, 1e-9));
    assert!(approx(histogram.quantile(0.5), 50.0, 1e-9));
    assert!(approx(histogram.quantile(0.9), 90.0, 1e-9));

    let from_hist = RasterSampleStats::from_histogram(histogram.clone()).expect("直方图统计");
    assert_eq!(from_hist.valid_count, 40);
    assert!(approx(from_hist.mean, 50.0, 1e-9), "分箱中点均值");
    assert!(approx(from_hist.std_dev, 27.950_849_712_797_3, 1e-6));
    assert!(RasterHistogram::from_counts(0.0, 1.0, vec![]).is_err());
    assert!(RasterHistogram::from_counts(0.0, 1.0, vec![0, 0]).is_err());
    assert!(RasterHistogram::from_counts(2.0, 1.0, vec![1]).is_err());
    assert!(
        RasterSampleStats::from_histogram(RasterHistogram {
            min: 0.0,
            max: 1.0,
            bins: vec![0],
        })
        .is_err()
    );
}

#[test]
fn raster_symbol_stretch_linear_minmax_endpoints() {
    let samples = [10.0, 20.0, 30.0, 40.0, 50.0, -9999.0];
    let stats = RasterSampleStats::from_samples(&samples, Some(-9999.0)).expect("统计");
    let range = ValueRange::new(0.0, 50.0).expect("值域");
    let ramp = ColorRamp::grayscale();

    let method = StretchMethod::linear(20.0, 40.0).expect("线性拉伸");
    let resolved = method.resolve(&stats).expect("解析线性拉伸");
    assert_eq!(
        resolved,
        Stretch::Linear {
            min: 20.0,
            max: 40.0
        }
    );
    assert!(approx(f64::from(resolved.apply(20.0)), 0.0, 1e-6));
    assert!(approx(f64::from(resolved.apply(30.0)), 0.5, 1e-6));
    assert!(approx(f64::from(resolved.apply(40.0)), 1.0, 1e-6));
    assert!(approx(f64::from(resolved.apply(10.0)), 0.0, 1e-6));
    assert!(approx(f64::from(resolved.apply(50.0)), 1.0, 1e-6));
    let linear_lut = StretchLut::build(&resolved, &ramp, range);
    assert_eq!(linear_lut.entries()[0], [0, 0, 0, 255], "LUT 起点");
    assert_eq!(linear_lut.entries()[255], [255, 255, 255, 255], "LUT 终点");
    assert!(linear_lut.entries()[102][0] <= 2, "数据值 20 → 色带起点");
    assert!(
        linear_lut.entries()[255 - 51][0] >= 253,
        "数据值 40 附近 → 接近白"
    );
    assert!(
        linear_lut.entries()[153][0].abs_diff(128) <= 2,
        "数据值 30 → 中灰"
    );

    let minmax = StretchMethod::min_max().resolve(&stats).expect("最小最大");
    assert_eq!(
        minmax,
        Stretch::MinMax {
            min: 10.0,
            max: 50.0
        }
    );
    assert_eq!(minmax.bounds(), Some((10.0, 50.0)));
    assert!(approx(f64::from(minmax.apply(10.0)), 0.0, 1e-6));
    assert!(approx(f64::from(minmax.apply(30.0)), 0.5, 1e-6));
    assert!(approx(f64::from(minmax.apply(50.0)), 1.0, 1e-6));
    let minmax_lut = StretchLut::build(&minmax, &ramp, range);
    assert_eq!(
        minmax_lut.entries()[0],
        [0, 0, 0, 255],
        "低于样本最小值 → 黑"
    );
    assert!(minmax_lut.entries()[51][0] <= 2, "样本最小值 10 → 黑");
    assert_eq!(minmax_lut.entries()[255], [255, 255, 255, 255]);
    assert!(minmax_lut.entries()[153][0].abs_diff(128) <= 2);

    assert!(StretchMethod::linear(10.0, 10.0).is_err());
    assert!(StretchMethod::linear(f64::NAN, 10.0).is_err());
    assert!(StretchMethod::linear(0.0, f64::INFINITY).is_err());
}

#[test]
fn raster_symbol_stretch_stddev_and_percent_clip() {
    let stats = stats_0_to_100();
    let range = ValueRange::new(0.0, 100.0).expect("值域");
    let ramp = ColorRamp::grayscale();

    // 0..=100 均匀整数：均值 50，总体标准差 sqrt(850)
    assert!(approx(stats.mean, 50.0, 1e-12));
    assert!(approx(stats.std_dev, 850.0f64.sqrt(), 1e-12));
    assert_eq!(StretchMethod::std_dev().factor(), Some(2.0));

    let stddev = StretchMethod::std_dev();
    let resolved = stddev.resolve(&stats).expect("标准差拉伸");
    let Stretch::StdDev {
        mean,
        std_dev,
        factor,
    } = resolved
    else {
        panic!("应解析为标准差拉伸: {resolved:?}");
    };
    assert!(approx(mean, 50.0, 1e-12));
    assert!(approx(std_dev, 850.0f64.sqrt(), 1e-12));
    assert!(approx(f64::from(factor), 2.0, 1e-9));
    let (low, high) = resolved.bounds().expect("标准差范围");
    assert!(approx(low, 50.0 - 2.0 * 850.0f64.sqrt(), 1e-9));
    assert!(approx(high, 50.0 + 2.0 * 850.0f64.sqrt(), 1e-9));
    assert!(approx(f64::from(resolved.apply(mean)), 0.5, 1e-6));
    assert!(approx(f64::from(resolved.apply(low)), 0.0, 1e-6));
    assert!(approx(f64::from(resolved.apply(high)), 1.0, 1e-6));
    assert!(
        approx(f64::from(resolved.apply(high + 25.0)), 1.0, 1e-6),
        "上越界钳制"
    );
    let stddev_lut = StretchLut::build(&resolved, &ramp, range);
    assert!(stddev_lut.entries()[128][0].abs_diff(stddev_lut.entries()[127][0]) <= 1);
    let expected_at_range_max = (f64::from(resolved.apply(100.0)) * 255.0).round() as u8;
    assert_eq!(
        stddev_lut.entries()[255][0],
        expected_at_range_max,
        "值域上限 100 低于均值 + 2σ（约 108.3），应按 σ 映射而非白色"
    );
    assert!(stddev_lut.entries()[255][0] > 225 && stddev_lut.entries()[255][0] < 245);

    // 自定义倍数 1σ：区间更窄
    let one_sigma = StretchMethod::std_dev_with_factor(1.0)
        .expect("1σ")
        .resolve(&stats)
        .expect("解析 1σ");
    let (one_low, one_high) = one_sigma.bounds().expect("1σ 范围");
    assert!(approx(one_low, 50.0 - 850.0f64.sqrt(), 1e-9));
    assert!(approx(one_high, 50.0 + 850.0f64.sqrt(), 1e-9));
    assert!(one_sigma.apply(50.0 + 850.0f64.sqrt() + 1.0) >= 1.0 - 1e-6);

    // 百分比截断：默认每侧 2%，断点等于直方图分位值
    let default_clip = StretchMethod::percent_clip();
    assert_eq!(default_clip.percent(), Some(2.0));
    let resolved = default_clip.resolve(&stats).expect("百分比截断");
    let Stretch::PercentClip { min, max, percent } = resolved else {
        panic!("应解析为百分比截断: {resolved:?}");
    };
    assert!(approx(f64::from(percent), 2.0, 1e-9));
    assert!(approx(min, stats.quantile(0.02), 1e-9));
    assert!(approx(max, stats.quantile(0.98), 1e-9));
    assert!(min > 0.0 && max < 100.0, "2% 截断应排除两端极值");
    assert!(approx(f64::from(resolved.apply(min)), 0.0, 1e-6));
    assert!(approx(f64::from(resolved.apply(max)), 1.0, 1e-6));

    let clip10 = StretchMethod::percent_clip_with(10.0)
        .expect("10% 截断")
        .resolve(&stats)
        .expect("解析 10% 截断");
    let (clip_low, clip_high) = clip10.bounds().expect("10% 范围");
    assert!(approx(clip_low, stats.quantile(0.10), 1e-9));
    assert!(approx(clip_high, stats.quantile(0.90), 1e-9));
    assert!(
        clip_low > 5.0 && clip_low < 12.0,
        "10% 下限约 9.8，实际 {clip_low}"
    );
    assert!(
        clip_high > 88.0 && clip_high < 95.0,
        "10% 上限约 90.2，实际 {clip_high}"
    );
    assert_ne!(
        StretchLut::build(&clip10, &ramp, range).entries(),
        StretchLut::build(&Stretch::linear(0.0, 100.0).expect("线性"), &ramp, range).entries()
    );

    let clip0 = StretchMethod::percent_clip_with(0.0)
        .expect("0% 截断")
        .resolve(&stats)
        .expect("解析 0% 截断");
    assert_eq!(clip0.bounds(), Some((0.0, 100.0)));

    // 校验失败
    assert!(StretchMethod::std_dev_with_factor(0.0).is_err());
    assert!(StretchMethod::std_dev_with_factor(-1.0).is_err());
    assert!(StretchMethod::std_dev_with_factor(f32::NAN).is_err());
    assert!(StretchMethod::percent_clip_with(50.0).is_err());
    assert!(StretchMethod::percent_clip_with(-1.0).is_err());
    assert!(StretchMethod::percent_clip_with(f32::INFINITY).is_err());

    // 常量数据（标准差 0）：有效值映射到色带中点且不除零
    let constant = Stretch::std_dev(5.0, 0.0, 2.0).expect("常量标准差拉伸");
    assert_eq!(constant.bounds(), None);
    assert!(approx(f64::from(constant.apply(5.0)), 0.5, 1e-6));
    assert_eq!(constant.apply(f64::NAN), 0.0);
}

#[test]
fn raster_symbol_stretch_equalize_distribution_and_constant() {
    let samples = [
        0.0, 0.0, 0.0, 0.0, 10.0, 10.0, 20.0, 20.0, 20.0, 20.0, 20.0, 90.0,
    ];
    let stats = RasterSampleStats::from_samples(&samples, None).expect("统计");
    let range = ValueRange::new(0.0, 90.0).expect("值域");
    let ramp = ColorRamp::grayscale();

    let equalize = StretchMethod::equalize()
        .resolve(&stats)
        .expect("直方图均衡");
    let Stretch::Equalize { min, max, .. } = equalize else {
        panic!("应解析为直方图均衡: {equalize:?}");
    };
    assert!(approx(min, 0.0, 1e-12));
    assert!(approx(max, 90.0, 1e-12));
    assert_eq!(equalize.bounds(), Some((0.0, 90.0)));
    assert_eq!(equalize.apply(0.0), 0.0, "最低值映射到色带 0");
    assert!(
        approx(f64::from(equalize.apply(90.0)), 1.0, 1e-6),
        "最高值映射到色带 1"
    );
    let equalized_10 = f64::from(equalize.apply(10.0));
    let linear_10 = f64::from(Stretch::linear(0.0, 90.0).expect("线性").apply(10.0));
    assert!(
        equalized_10 > linear_10 + 0.1,
        "偏态低值经均衡后被抬升：{equalized_10} vs {linear_10}"
    );
    assert!(approx(equalized_10, 0.25, 0.01), "CDF 均衡后 10 约在 0.25");

    let lut = StretchLut::build(&equalize, &ramp, range);
    assert_eq!(lut.entries()[0][0], 0, "均衡 LUT 起点为黑");
    assert_eq!(lut.entries()[255][0], 255, "均衡 LUT 终点为白");
    assert!(
        lut.entries()
            .windows(2)
            .all(|pair| pair[0][0] <= pair[1][0]),
        "均衡 LUT 应单调不减"
    );
    assert!(
        lut.entries()[128][0] > 200,
        "偏态数据中值经均衡后接近白，实际 {}",
        lut.entries()[128][0]
    );
    let linear_lut = StretchLut::build(&Stretch::linear(0.0, 90.0).expect("线性"), &ramp, range);
    assert_ne!(lut.entries(), linear_lut.entries(), "均衡与线性 LUT 不同");

    // 常量数据：全部落入同一箱，统一映射到色带中点（128），不产生 NaN/除零
    let constant_stats =
        RasterSampleStats::from_samples(&[5.0, 5.0, 5.0, f64::NAN], None).expect("常量统计");
    let constant = StretchMethod::equalize()
        .resolve(&constant_stats)
        .expect("常量均衡");
    let constant_lut = StretchLut::build(
        &constant,
        &ramp,
        ValueRange::new(5.0, 5.0)
            .ok()
            .unwrap_or(ValueRange { min: 4.0, max: 6.0 }),
    );
    assert!(
        constant_lut
            .entries()
            .iter()
            .all(|entry| *entry == [128, 128, 128, 255]),
        "常量数据均衡 LUT 全部为中灰"
    );
    assert!(approx(f64::from(constant.apply(5.0)), 128.0 / 255.0, 1e-3));
}

#[test]
fn raster_symbol_stretch_switch_rebuilds_lut_without_rechanging_value_range() {
    let stats = stats_0_to_100();
    let range = ValueRange::new(0.0, 100.0).expect("值域");
    let style = RasterStyle::new(RasterDataType::UInt8, ColorRamp::grayscale())
        .with_value_range(range)
        .with_stretch(Stretch::linear(20.0, 80.0).expect("基线拉伸"));
    assert_eq!(style.value_range, range);
    let base_lut = style.build_lut();
    assert_eq!(base_lut.entries().len(), 256);
    assert_eq!(base_lut.bytes().len(), 1024);

    let tile = RasterTile::new(
        4,
        1,
        1,
        RasterDataType::UInt8,
        RasterData::from_f64_values(RasterDataType::UInt8, &[0.0, 25.0, 50.0, 75.0]),
        None,
    )
    .expect("瓦片");
    let base_image =
        TileImage::from_raster_tile(&tile, style.bands, style.value_range).expect("瓦片归一化");

    let methods = [
        StretchMethod::linear(10.0, 90.0).expect("线性"),
        StretchMethod::min_max(),
        StretchMethod::std_dev(),
        StretchMethod::percent_clip(),
        StretchMethod::equalize(),
    ];
    let mut luts: Vec<StretchLut> = Vec::new();
    for method in methods {
        let switched = style
            .clone()
            .with_stretch_method(method, &stats)
            .expect("解析拉伸方式");
        assert_eq!(switched.value_range, range, "切换拉伸不改变归一化值域");
        assert_eq!(switched.bands, style.bands, "切换拉伸不改变波段组合");
        assert_eq!(switched.ramp, style.ramp, "切换拉伸不改变色带");
        let lut = switched.build_lut();
        assert_eq!(lut.entries().len(), 256);
        assert_eq!(lut.bytes().len(), 1024);
        assert_ne!(lut, base_lut, "{method:?} 应产生不同 LUT");
        let image = TileImage::from_raster_tile(&tile, switched.bands, switched.value_range)
            .expect("瓦片归一化");
        assert_eq!(image, base_image, "瓦片归一化字节不随拉伸方式变化");
        for (value, expected) in [
            (0.0, 0.0f32),
            (25.0, 0.25),
            (50.0, 0.5),
            (75.0, 0.75),
            (100.0, 1.0),
        ] {
            assert!(
                (switched.value_range.normalize(value) - expected).abs() < 1e-6,
                "ValueRange 归一化口径保持不变: {value} -> {expected}"
            );
        }
        luts.push(lut);
    }
    // 各方式 LUT 两两不同（线性 10..90、最小最大、2σ、2% 截断、均衡）
    for i in 0..luts.len() {
        for j in (i + 1)..luts.len() {
            assert_ne!(luts[i], luts[j], "不同拉伸方式 LUT 应不同");
        }
    }

    // 色带切换：同拉伸同值域，仅 LUT 变化
    let with_viridis = style
        .clone()
        .with_stretch_method(StretchMethod::std_dev(), &stats)
        .expect("解析拉伸")
        .with_ramp(ColorRamp::viridis());
    assert_eq!(with_viridis.value_range, range);
    let gray = style
        .clone()
        .with_stretch_method(StretchMethod::std_dev(), &stats)
        .expect("解析拉伸");
    assert_ne!(
        with_viridis.build_lut(),
        gray.build_lut(),
        "色带切换重建 LUT"
    );
    assert_eq!(
        TileImage::from_raster_tile(&tile, with_viridis.bands, with_viridis.value_range)
            .expect("归一化"),
        base_image
    );
}

#[test]
fn raster_symbol_classification_equal_interval_quantile_manual() {
    let stats = stats_0_to_100();
    let ramp = ColorRamp::grayscale();

    // 等间隔 4 级：0, 25, 50, 75, 100
    let equal = ClassificationSpec::new(
        ClassificationMethod::EqualInterval { classes: 4 },
        ramp.clone(),
    )
    .resolve(&stats)
    .expect("等间隔分类");
    assert_eq!(equal.breaks.len(), 5, "4 级应有 5 个边界");
    assert_eq!(equal.class_count(), 4);
    assert_eq!(equal.classes.len(), 4, "每级一个颜色");
    for (actual, expected) in equal.breaks.iter().zip([0.0, 25.0, 50.0, 75.0, 100.0]) {
        assert!(
            approx(*actual, expected, 1e-9),
            "断点 {actual} != {expected}"
        );
    }
    for (index, class) in equal.classes.iter().enumerate() {
        assert!(approx(class.min, equal.breaks[index], 1e-12));
        assert!(approx(class.max, equal.breaks[index + 1], 1e-12));
    }
    assert_eq!(equal.class_index(-5.0), Some(0), "低于首级归第 0 级");
    assert_eq!(equal.class_index(0.0), Some(0));
    assert_eq!(equal.class_index(24.99), Some(0));
    assert_eq!(equal.class_index(25.0), Some(1), "断点值归上一级");
    assert_eq!(equal.class_index(49.99), Some(1));
    assert_eq!(equal.class_index(50.0), Some(2));
    assert_eq!(equal.class_index(75.0), Some(3));
    assert_eq!(equal.class_index(100.0), Some(3), "最高值归末级");
    assert_eq!(equal.class_index(120.0), Some(3), "高于末级归末级");
    assert_eq!(equal.class_index(f64::NAN), None);
    assert_eq!(equal.color_for(30.0), Some(equal.classes[1].color));

    // 分位数 4 级
    let quantile =
        ClassificationSpec::new(ClassificationMethod::Quantile { classes: 4 }, ramp.clone())
            .resolve(&stats)
            .expect("分位数分类");
    assert_eq!(quantile.breaks.len(), 5);
    assert_eq!(quantile.class_count(), 4);
    assert_eq!(quantile.classes.len(), 4);
    assert!(approx(quantile.breaks[0], 0.0, 1e-9));
    assert!(approx(quantile.breaks[4], 100.0, 1e-9));
    assert!(
        quantile.breaks.windows(2).all(|pair| pair[0] < pair[1]),
        "均匀样本分位断点应严格递增: {:?}",
        quantile.breaks
    );
    assert!(quantile.breaks[1] > 20.0 && quantile.breaks[1] < 30.0);
    assert!(quantile.breaks[2] > 45.0 && quantile.breaks[2] < 55.0);
    assert!(quantile.breaks[3] > 70.0 && quantile.breaks[3] < 80.0);
    assert_eq!(quantile.class_index(100.0), Some(3));
    assert_eq!(quantile.color_for(100.0), Some(quantile.classes[3].color));

    // 手动断点 [20, 50] + 显式每级颜色
    let colors = vec![
        flat_color(1.0, 0.0, 0.0),
        flat_color(0.0, 1.0, 0.0),
        flat_color(0.0, 0.0, 1.0),
    ];
    let manual = ClassificationSpec::new(
        ClassificationMethod::Manual {
            breaks: vec![20.0, 50.0],
        },
        ramp.clone(),
    )
    .with_colors(colors.clone())
    .resolve(&stats)
    .expect("手动分类");
    assert_eq!(manual.breaks, vec![0.0, 20.0, 50.0, 100.0]);
    assert_eq!(manual.class_count(), 3);
    assert_eq!(manual.classes[0].color, colors[0]);
    assert_eq!(manual.classes[1].color, colors[1]);
    assert_eq!(manual.classes[2].color, colors[2]);
    assert_eq!(manual.class_index(19.99), Some(0));
    assert_eq!(manual.class_index(20.0), Some(1));
    assert_eq!(manual.class_index(49.99), Some(1));
    assert_eq!(manual.class_index(50.0), Some(2));
    assert_eq!(manual.class_index(100.0), Some(2));
    assert_eq!(manual.color_for(50.0), Some(colors[2]));

    // 无效规格
    assert!(
        ClassificationSpec::new(
            ClassificationMethod::EqualInterval { classes: 0 },
            ramp.clone()
        )
        .resolve(&stats)
        .is_err()
    );
    assert!(
        ClassificationSpec::new(
            ClassificationMethod::Manual {
                breaks: vec![50.0, 20.0]
            },
            ramp.clone()
        )
        .resolve(&stats)
        .is_err()
    );
    assert!(
        ClassificationSpec::new(
            ClassificationMethod::Manual {
                breaks: vec![120.0]
            },
            ramp.clone()
        )
        .resolve(&stats)
        .is_err()
    );
    assert!(
        ClassificationSpec::new(
            ClassificationMethod::Manual {
                breaks: vec![20.0, 50.0]
            },
            ramp.clone()
        )
        .with_colors(vec![colors[0], colors[1]])
        .resolve(&stats)
        .is_err()
    );
    assert!(
        ClassificationSpec::new(ClassificationMethod::EqualInterval { classes: 1 }, ramp)
            .with_colors(vec![flat_color(1.5, 0.0, 0.0)])
            .resolve(&stats)
            .is_err()
    );
}

#[test]
fn raster_symbol_classification_lut_colors_and_color_table() {
    let stats = stats_0_to_100();
    let range = ValueRange::new(0.0, 100.0).expect("值域");
    let colors = vec![
        flat_color(1.0, 0.0, 0.0),
        flat_color(0.0, 1.0, 0.0),
        flat_color(0.0, 0.0, 1.0),
    ];
    let spec = ClassificationSpec::new(
        ClassificationMethod::Manual {
            breaks: vec![20.0, 50.0],
        },
        ColorRamp::grayscale(),
    )
    .with_colors(colors.clone());
    let classification = spec.resolve(&stats).expect("手动分类");
    let lut = classification.build_lut(range).expect("分类 LUT");
    assert_eq!(lut.entries().len(), 256);
    assert_eq!(lut.entries()[0], [255, 0, 0, 255], "0 → 第 0 级红");
    assert_eq!(lut.entries()[50], [255, 0, 0, 255], "约 19.6 → 第 0 级");
    assert_eq!(lut.entries()[51], [0, 255, 0, 255], "约 20.0 → 第 1 级绿");
    assert_eq!(lut.entries()[127], [0, 255, 0, 255], "约 49.8 → 第 1 级");
    assert_eq!(lut.entries()[128], [0, 0, 255, 255], "约 50.2 → 第 2 级蓝");
    assert_eq!(lut.entries()[255], [0, 0, 255, 255], "100 → 末级蓝");
    assert!(
        lut.entries()
            .iter()
            .all(|entry| colors.iter().any(|color| *entry
                == [
                    (color[0] * 255.0).round() as u8,
                    (color[1] * 255.0).round() as u8,
                    (color[2] * 255.0).round() as u8,
                    (color[3] * 255.0).round() as u8,
                ])),
        "分类 LUT 只含每级颜色（离散、不插值）"
    );

    // 解析结果作为颜色表覆盖接入 RasterStyle：值域/波段不变，仍按 LUT-only 切换
    let style = RasterStyle::new(RasterDataType::UInt8, ColorRamp::grayscale())
        .with_value_range(range)
        .with_color_table(lut.clone());
    assert_eq!(style.value_range, range);
    assert_eq!(style.bands, BandCombination::Single(0));
    assert_eq!(style.build_lut(), lut);
    let base =
        RasterStyle::new(RasterDataType::UInt8, ColorRamp::grayscale()).with_value_range(range);
    assert_ne!(style.build_lut(), base.build_lut());

    // 自动配色：每级颜色数等于分级数
    let auto = ClassificationSpec::new(
        ClassificationMethod::EqualInterval { classes: 5 },
        ColorRamp::viridis(),
    )
    .resolve(&stats)
    .expect("自动配色分类");
    assert_eq!(auto.class_count(), 5);
    assert_eq!(auto.classes.len(), 5);
    assert_eq!(auto.classes[0].color, ColorRamp::viridis().sample(0.1));
    assert_eq!(auto.classes[4].color, ColorRamp::viridis().sample(0.9));
}

#[test]
fn raster_symbol_unique_values_lut_and_nodata_transparency() {
    let range = ValueRange::new(0.0, 255.0).expect("值域");
    let entries = vec![
        UniqueValueEntry::new(1.0, flat_color(1.0, 0.0, 0.0)),
        UniqueValueEntry::new(2.0, flat_color(0.0, 1.0, 0.0)),
        UniqueValueEntry::new(3.0, flat_color(0.0, 0.0, 1.0)),
    ];
    let spec = UniqueValuesSpec::new(entries.clone());
    let lut = spec.build_lut(range).expect("唯一值 LUT");
    assert_eq!(lut.entries().len(), 256);
    assert_eq!(lut.bytes().len(), 1024);
    assert_eq!(lut.entries()[0], [0, 0, 0, 0], "未匹配默认透明");
    assert_eq!(lut.entries()[1], [255, 0, 0, 255], "1 → 红");
    assert_eq!(lut.entries()[2], [0, 255, 0, 255], "2 → 绿");
    assert_eq!(lut.entries()[3], [0, 0, 255, 255], "3 → 蓝");
    assert_eq!(lut.entries()[4], [0, 0, 0, 0]);
    assert_eq!(lut.entries()[254], [0, 0, 0, 0]);

    // other 颜色填充未匹配条目，唯一值条目仍覆盖
    let with_other = UniqueValuesSpec::new(entries.clone())
        .with_other(flat_color(0.5, 0.5, 0.5))
        .build_lut(range)
        .expect("唯一值 LUT（other）");
    assert_eq!(with_other.entries()[0], [128, 128, 128, 255]);
    assert_eq!(with_other.entries()[1], [255, 0, 0, 255]);
    assert_eq!(with_other.entries()[9], [128, 128, 128, 255]);

    // 唯一值超出值域 / 颜色非法 → 错误
    let outside = UniqueValuesSpec::new(vec![UniqueValueEntry::new(
        300.0,
        flat_color(1.0, 0.0, 0.0),
    )]);
    assert!(outside.build_lut(range).is_err());
    let bad_color =
        UniqueValuesSpec::new(vec![UniqueValueEntry::new(1.0, flat_color(2.0, 0.0, 0.0))]);
    assert!(bad_color.build_lut(range).is_err());

    // 通过统一符号规格解析（唯一值不需要统计量，但接口与其它符号统一）
    let stats = RasterSampleStats::from_samples(&[1.0, 2.0, 3.0], None).expect("统计");
    let symbol = RasterSymbolSpec::unique_values(spec);
    let resolved = symbol.resolve(range, &stats).expect("解析唯一值符号");
    assert_eq!(resolved, ResolvedRasterSymbol::Lut(lut.clone()));

    // NoData：瓦片 alpha=0 透明，且不染上唯一值颜色
    let tile = RasterTile::new(
        4,
        1,
        1,
        RasterDataType::UInt8,
        RasterData::from_f64_values(RasterDataType::UInt8, &[1.0, 2.0, 9.0, 3.0]),
        Some(9.0),
    )
    .expect("瓦片");
    let image =
        TileImage::from_raster_tile(&tile, BandCombination::Single(0), range).expect("归一化");
    assert_eq!(image.pixel(0, 0), Some([1, 1, 1, 255]));
    assert_eq!(image.pixel(1, 0), Some([2, 2, 2, 255]));
    assert_eq!(image.pixel(2, 0), Some([0, 0, 0, 0]), "NoData 像元透明");
    assert_eq!(image.pixel(3, 0), Some([3, 3, 3, 255]));
    let color_at = |x: u32| -> [u8; 4] {
        let pixel = image.pixel(x, 0).expect("像素");
        let entry = lut.entries()[pixel[0] as usize];
        [
            entry[0],
            entry[1],
            entry[2],
            (u16::from(entry[3]) * u16::from(pixel[3]) / 255) as u8,
        ]
    };
    assert_eq!(color_at(0), [255, 0, 0, 255], "值 1 → 红");
    assert_eq!(color_at(1), [0, 255, 0, 255], "值 2 → 绿");
    assert_eq!(color_at(2)[3], 0, "NoData 合成后仍透明");
    assert_eq!(color_at(3), [0, 0, 255, 255], "值 3 → 蓝");
}

#[test]
fn raster_symbol_rgb_true_color_and_multiband_mapping() {
    // 2×2、3 波段：像素 (0,0)=(10,20,30)，(1,0)=(200,100,50)，(0,1)=NoData， (1,1)=(255,0,128)
    let values = vec![
        10.0, 20.0, 30.0, 200.0, 100.0, 50.0, 9.0, 9.0, 9.0, 255.0, 0.0, 128.0,
    ];
    let tile = RasterTile::new(
        2,
        2,
        3,
        RasterDataType::UInt8,
        RasterData::from_f64_values(RasterDataType::UInt8, &values),
        Some(9.0),
    )
    .expect("瓦片");
    let range = ValueRange::new(0.0, 255.0).expect("值域");

    // BandCombination::Rgb 真彩色/多波段组合（波段顺序可重排）
    let reordered = BandCombination::Rgb {
        red: 2,
        green: 0,
        blue: 1,
    };
    assert!(reordered.is_rgb());
    let image = TileImage::from_raster_tile(&tile, reordered, range).expect("RGB 归一化");
    assert_eq!(image.pixel(0, 0), Some([30, 10, 20, 255]));
    assert_eq!(image.pixel(1, 0), Some([50, 200, 100, 255]));
    assert_eq!(
        image.pixel(0, 1),
        Some([0, 0, 0, 0]),
        "任一通道 NoData → 透明"
    );
    assert_eq!(image.pixel(1, 1), Some([128, 255, 0, 255]));

    let true_color = RgbMapping::true_color();
    assert_eq!(true_color.bands(), [0, 1, 2]);
    true_color.validate(3).expect("真彩色映射合法");
    let true_image = true_color.to_tile_image(&tile).expect("真彩色瓦片");
    assert_eq!(true_image.pixel(0, 0), Some([10, 20, 30, 255]));
    assert_eq!(true_image.pixel(1, 0), Some([200, 100, 50, 255]));
    assert_eq!(true_image.pixel(0, 1), Some([0, 0, 0, 0]));
    assert_eq!(true_image.pixel(1, 1), Some([255, 0, 128, 255]));

    // 自定义通道顺序 + 逐通道值域
    let custom = RgbMapping::new(2, 0, 1)
        .with_range(0, ValueRange::new(0.0, 50.0).expect("R 值域"))
        .expect("R 通道")
        .with_range(1, ValueRange::new(0.0, 100.0).expect("G 值域"))
        .expect("G 通道")
        .with_range(2, ValueRange::new(0.0, 255.0).expect("B 值域"))
        .expect("B 通道");
    assert_eq!(
        custom.normalize_pixel([30.0, 10.0, 20.0]),
        Some([153, 26, 20])
    );
    assert_eq!(custom.normalize_pixel([f64::NAN, 10.0, 20.0]), None);
    let custom_image = custom.to_tile_image(&tile).expect("自定义 RGB 瓦片");
    assert_eq!(custom_image.pixel(0, 0), Some([153, 26, 20, 255]));
    assert_eq!(custom_image.pixel(1, 0), Some([255, 255, 100, 255]));
    assert_eq!(custom_image.pixel(0, 1), Some([0, 0, 0, 0]));
    assert_eq!(custom_image.pixel(1, 1), Some([255, 255, 0, 255]));

    // 校验
    assert!(RgbMapping::new(0, 1, 3).validate(3).is_err());
    assert!(RgbMapping::new(0, 1, 2).with_range(3, range).is_err());
    assert!(
        RgbMapping::new(0, 1, 2)
            .with_range(0, ValueRange { min: 5.0, max: 5.0 })
            .is_err(),
        "with_range 应校验值为有限且 max > min"
    );
    assert!(
        RgbMapping::new(0, 1, 3).to_tile_image(&tile).is_err(),
        "波段越界应报错"
    );
}

#[test]
fn raster_symbol_color_ramps_endpoints_and_interpolation() {
    let ramps = [
        ("grayscale", ColorRamp::grayscale(), 2),
        ("elevation", ColorRamp::elevation(), 4),
        ("viridis", ColorRamp::viridis(), 5),
        ("terrain", ColorRamp::terrain(), 5),
        ("red_blue", ColorRamp::red_blue(), 3),
    ];
    for (name, ramp, stop_count) in ramps {
        assert_eq!(ramp.stops().len(), stop_count, "{name} 色标数");
        assert!(
            ramp.stops().windows(2).all(|pair| pair[0].t < pair[1].t),
            "{name} 色标位置严格递增"
        );
        for stop in ramp.stops() {
            assert!((0.0..=1.0).contains(&stop.t));
            assert!(
                stop.color
                    .iter()
                    .all(|channel| (0.0..=1.0).contains(channel))
            );
        }
        let first = ramp.stops()[0];
        let last = ramp.stops()[ramp.stops().len() - 1];
        assert_eq!(ramp.sample(0.0), first.color, "{name} 起点");
        assert_eq!(ramp.sample(1.0), last.color, "{name} 终点");
        assert_eq!(ramp.sample(-1.0), first.color, "{name} 下越界钳制");
        assert_eq!(ramp.sample(2.0), last.color, "{name} 上越界钳制");
        assert_eq!(ramp.sample(f32::NAN), first.color, "{name} NaN 按 0");
        // 每段中点线性插值正确
        for pair in ramp.stops().windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let mid = a.t + (b.t - a.t) * 0.5;
            let color = ramp.sample(mid);
            for channel in 0..4 {
                let expected = (a.color[channel] + b.color[channel]) * 0.5;
                assert!(
                    (color[channel] - expected).abs() < 1e-5,
                    "{name} 通道 {channel} 中点插值: {} != {expected}",
                    color[channel]
                );
            }
        }
    }

    // 精确两色色带：红 → 蓝，t=0.25/0.5/0.75 线性插值
    let red_blue = ColorRamp::new(vec![
        RampStop {
            t: 0.0,
            color: flat_color(1.0, 0.0, 0.0),
        },
        RampStop {
            t: 1.0,
            color: flat_color(0.0, 0.0, 1.0),
        },
    ])
    .expect("红蓝色带");
    assert_eq!(red_blue.sample(0.0), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(red_blue.sample(0.25), [0.75, 0.0, 0.25, 1.0]);
    assert_eq!(red_blue.sample(0.5), [0.5, 0.0, 0.5, 1.0]);
    assert_eq!(red_blue.sample(0.75), [0.25, 0.0, 0.75, 1.0]);
    assert_eq!(red_blue.sample(1.0), [0.0, 0.0, 1.0, 1.0]);

    // 反转色带：位置 1-t 且色标反序
    let reversed = red_blue.reversed();
    assert_eq!(reversed.stops()[0].t, 0.0);
    assert_eq!(reversed.stops()[0].color, [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(reversed.sample(0.25), red_blue.sample(0.75));
    assert_eq!(reversed.sample(0.5), red_blue.sample(0.5));

    // 色带 LUT：端点与中间插值（值域 0..=255、灰度/红蓝）
    let range = ValueRange::new(0.0, 255.0).expect("值域");
    let stretch = Stretch::linear(0.0, 255.0).expect("线性");
    let gray_lut = StretchLut::build(&stretch, &ColorRamp::grayscale(), range);
    assert_eq!(gray_lut.entries()[0], [0, 0, 0, 255]);
    assert_eq!(gray_lut.entries()[128], [128, 128, 128, 255]);
    assert_eq!(gray_lut.entries()[255], [255, 255, 255, 255]);
    let rgb_lut = StretchLut::build(&stretch, &red_blue, range);
    assert_eq!(rgb_lut.entries()[0], [255, 0, 0, 255]);
    assert_eq!(rgb_lut.entries()[128], [127, 0, 128, 255]);
    assert_eq!(rgb_lut.entries()[255], [0, 0, 255, 255]);
    for name in ["viridis", "terrain", "red_blue", "elevation"] {
        let ramp = match name {
            "viridis" => ColorRamp::viridis(),
            "terrain" => ColorRamp::terrain(),
            "red_blue" => ColorRamp::red_blue(),
            _ => ColorRamp::elevation(),
        };
        let lut = StretchLut::build(&stretch, &ramp, range);
        assert_eq!(lut.entries().len(), 256, "{name} LUT 大小");
        assert_eq!(lut.bytes().len(), 1024, "{name} LUT 字节数");
        let first = ramp.sample(0.0);
        let last = ramp.sample(1.0);
        assert_eq!(lut.entries()[0][3], 255, "{name} alpha");
        for channel in 0..4 {
            assert!(
                lut.entries()[0][channel]
                    .abs_diff((first[channel].clamp(0.0, 1.0) * 255.0).round() as u8)
                    <= 1,
                "{name} LUT 起点通道 {channel}"
            );
            assert!(
                lut.entries()[255][channel]
                    .abs_diff((last[channel].clamp(0.0, 1.0) * 255.0).round() as u8)
                    <= 1,
                "{name} LUT 终点通道 {channel}"
            );
        }
    }
}

#[test]
fn raster_symbol_specs_serde_roundtrip() {
    let range = ValueRange::new(0.0, 100.0).expect("值域");
    let stats = stats_0_to_100();

    let stretch = RasterSymbolSpec::stretch(StretchMethod::percent_clip(), ColorRamp::terrain());
    let json = serde_json::to_string(&stretch).expect("序列化拉伸规格");
    assert!(json.contains("percent_clip"), "JSON: {json}");
    let decoded: RasterSymbolSpec = serde_json::from_str(&json).expect("反序列化拉伸规格");
    assert_eq!(decoded, stretch);
    assert_eq!(
        decoded.build_lut(range, &stats).expect("解析 LUT"),
        stretch.build_lut(range, &stats).expect("解析 LUT"),
        "serde 往返后 LUT 一致"
    );

    // 默认参数可省略：std_dev 默认 2σ、percent_clip 默认 2%
    let default_stddev: StretchMethod =
        serde_json::from_str(r#"{"kind":"std_dev"}"#).expect("默认标准差");
    assert_eq!(default_stddev, StretchMethod::std_dev());
    let default_clip: StretchMethod =
        serde_json::from_str(r#"{"kind":"percent_clip"}"#).expect("默认百分比截断");
    assert_eq!(default_clip, StretchMethod::percent_clip());
    let explicit_stddev =
        serde_json::to_string(&StretchMethod::std_dev_with_factor(1.5).expect("1.5σ"))
            .expect("序列化标准差");
    assert_eq!(
        serde_json::from_str::<StretchMethod>(&explicit_stddev).expect("反序列化标准差"),
        StretchMethod::std_dev_with_factor(1.5).expect("1.5σ")
    );

    let classification = RasterSymbolSpec::classification(
        ClassificationSpec::new(
            ClassificationMethod::Quantile { classes: 4 },
            ColorRamp::viridis(),
        )
        .with_colors(vec![
            flat_color(0.1, 0.2, 0.3),
            flat_color(0.2, 0.3, 0.4),
            flat_color(0.3, 0.4, 0.5),
            flat_color(0.4, 0.5, 0.6),
        ]),
    );
    let json = serde_json::to_string(&classification).expect("序列化分类规格");
    let decoded: RasterSymbolSpec = serde_json::from_str(&json).expect("反序列化分类规格");
    assert_eq!(decoded, classification);
    assert_eq!(
        decoded.build_lut(range, &stats).expect("分类 LUT"),
        classification.build_lut(range, &stats).expect("分类 LUT")
    );

    let unique = RasterSymbolSpec::unique_values(
        UniqueValuesSpec::new(vec![
            UniqueValueEntry::new(1.0, flat_color(1.0, 0.0, 0.0)),
            UniqueValueEntry::new(2.0, flat_color(0.0, 1.0, 0.0)),
        ])
        .with_other(flat_color(0.5, 0.5, 0.5)),
    );
    let json = serde_json::to_string(&unique).expect("序列化唯一值规格");
    let decoded: RasterSymbolSpec = serde_json::from_str(&json).expect("反序列化唯一值规格");
    assert_eq!(decoded, unique);
    assert_eq!(
        decoded.resolve(range, &stats).expect("唯一值解析"),
        unique.resolve(range, &stats).expect("唯一值解析")
    );

    let rgb = RasterSymbolSpec::rgb(RgbMapping::new(2, 1, 0).with_ranges([
        ValueRange::new(0.0, 255.0).expect("R 值域"),
        ValueRange::new(-10.0, 10.0).expect("G 值域"),
        ValueRange::new(0.0, 1.0).expect("B 值域"),
    ]));
    let json = serde_json::to_string(&rgb).expect("序列化 RGB 规格");
    let decoded: RasterSymbolSpec = serde_json::from_str(&json).expect("反序列化 RGB 规格");
    assert_eq!(decoded, rgb);
    assert_eq!(
        decoded.resolve(range, &stats).expect("RGB 解析"),
        ResolvedRasterSymbol::Rgb(RgbMapping::new(2, 1, 0).with_ranges([
            ValueRange::new(0.0, 255.0).expect("R 值域"),
            ValueRange::new(-10.0, 10.0).expect("G 值域"),
            ValueRange::new(0.0, 1.0).expect("B 值域"),
        ]))
    );
    assert!(
        rgb.build_lut(range, &stats).is_err(),
        "RGB 直通符号不构建 LUT"
    );
}
