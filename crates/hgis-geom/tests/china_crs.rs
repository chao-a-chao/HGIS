//! T0015 中国坐标系测试集与校验。
//!
//! 覆盖：
//! - CGCS2000 3°/6° 带（带号版与中央经线版）EPSG 映射、中央经线与东/北坐标断言；
//! - Beijing 1954 / Xian 1980 6°/3° 带样例与基准变换口径（ballpark 警告）；
//! - 带号自动识别（由经度与由东坐标）与边界口径；
//! - 地方独立坐标系（自定义中央经线 / 偏移）与七参数样例。
//!
//! 口径说明见 `docs/04-中国坐标系口径.md`。
//! 仅在启用 `proj` 特性（默认）时运行；`--no-default-features` 下不编译本测试。

#![cfg(feature = "proj")]
// 测试样例表使用统一 4 位小数的坐标字面量（如 20_448_688.8557），不按 3 位分组小数部分。
#![allow(clippy::inconsistent_digit_grouping)]

use hgis_geom::proj::ProjPaths;
use hgis_geom::{
    ChinaDatum, Coord, Crs, GaussKrugerBand, GaussKrugerZone, LocalGaussKruger, SevenParameter,
    TransformPipeline, TransformWarning, gauss_kruger_epsg, normalize_zone_easting,
};

fn pipeline(tag: &str) -> (TransformPipeline, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "hgis-china-crs-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = ProjPaths::discover().with_cache_dir(dir.clone());
    (TransformPipeline::new(paths).unwrap(), dir)
}

fn transform_one(
    pipeline: &TransformPipeline,
    source: &str,
    target: &str,
    coord: Coord,
) -> (Coord, Vec<TransformWarning>) {
    let mut coords = [coord];
    let outcome = pipeline
        .transform_many(source, target, &mut coords)
        .unwrap_or_else(|err| panic!("{source} -> {target} 变换失败: {err}"));
    (coords[0], outcome.warnings)
}

fn assert_close(actual: f64, expected: f64, tolerance: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: 实际 {actual}, 期望 {expected}（容差 {tolerance}）"
    );
}

#[test]
fn cgcs2000_6_degree_zones() {
    let (pipeline, cache) = pipeline("cgcs6");
    let cases: &[(u32, u32, f64, f64)] = &[
        // (EPSG, 带号, 中央经线, 期望东坐标)
        (4491, 13, 75.0, 13_500_000.0),
        (4498, 20, 117.0, 20_500_000.0),
        (4501, 23, 135.0, 23_500_000.0),
        (4502, 13, 75.0, 500_000.0),
        (4509, 20, 117.0, 500_000.0),
        (4512, 23, 135.0, 500_000.0),
    ];
    for &(epsg, zone, cm, expected_x) in cases {
        let code = format!("EPSG:{epsg}");
        let (out, warnings) = transform_one(&pipeline, "EPSG:4490", &code, Coord::new(cm, 30.0));
        assert_close(out.x, expected_x, 1e-3, &format!("{code} 东坐标"));
        // GRS80 椭球中央经线 30°N 的子午线弧长
        assert_close(out.y, 3_320_113.3978, 1e-2, &format!("{code} 北坐标"));
        assert!(warnings.is_empty(), "{code} 不应有警告: {warnings:?}");

        // 往返回到地理坐标
        let (back, back_warnings) = transform_one(&pipeline, &code, "EPSG:4490", out);
        assert_close(back.x, cm, 1e-9, &format!("{code} 经度往返"));
        assert_close(back.y, 30.0, 1e-9, &format!("{code} 纬度往返"));
        assert!(back_warnings.is_empty(), "{code} 往返不应有警告");

        // 元数据识别
        let crs = Crs::from_epsg(epsg).unwrap();
        let identified = GaussKrugerZone::identify(&crs).unwrap();
        assert_eq!(identified.datum, ChinaDatum::Cgcs2000);
        assert_eq!(identified.band, GaussKrugerBand::Band6);
        assert_eq!(identified.zone, zone);
        assert_eq!(identified.central_meridian(), cm);
        assert_eq!(identified.false_easting(), expected_x);
    }
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn cgcs2000_3_degree_zones() {
    let (pipeline, cache) = pipeline("cgcs3");
    // 北京 116.4°E 落在 3° 带 39（中央经线 117°E）
    let (out, warnings) =
        transform_one(&pipeline, "EPSG:4490", "EPSG:4527", Coord::new(116.4, 39.9));
    assert_close(out.x, 39_448_688.8557, 1e-2, "CGCS2000 3° zone 39 东坐标");
    assert_close(out.y, 4_418_598.0013, 1e-2, "CGCS2000 3° zone 39 北坐标");
    assert!(warnings.is_empty());

    let (out_cm, warnings_cm) =
        transform_one(&pipeline, "EPSG:4490", "EPSG:4548", Coord::new(116.4, 39.9));
    assert_close(out_cm.x, 448_688.8557, 1e-2, "CGCS2000 3° CM 117E 东坐标");
    assert_close(out_cm.y, 4_418_598.0013, 1e-2, "CGCS2000 3° CM 117E 北坐标");
    assert!(warnings_cm.is_empty());
    // 带号版与中央经线版只差带号前缀
    assert_close(out.x - out_cm.x, 39_000_000.0, 1e-3, "带号前缀");

    // 全部 21 个 3° 带（25..=45）：中央经线上东坐标 = 带号×1e6+500000 / 500000
    for zone in 25..=45u32 {
        let cm = GaussKrugerBand::Band3.central_meridian(zone);
        for with_zone_number in [true, false] {
            let epsg = gauss_kruger_epsg(
                ChinaDatum::Cgcs2000,
                GaussKrugerBand::Band3,
                zone,
                with_zone_number,
            )
            .unwrap();
            let code = format!("EPSG:{epsg}");
            let (out, _) = transform_one(&pipeline, "EPSG:4490", &code, Coord::new(cm, 30.0));
            let expected_x = GaussKrugerBand::false_easting(zone, with_zone_number);
            assert_close(out.x, expected_x, 1e-3, &format!("{code} 中央经线东坐标"));
            assert_close(
                out.y,
                3_320_113.3978,
                1e-2,
                &format!("{code} 中央经线北坐标"),
            );
        }
    }
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn all_standard_epsg_codes_have_expected_names_and_identify() {
    let ctx = hgis_geom::proj::ProjContext::from_env().unwrap();
    let mut count = 0usize;
    for datum in ChinaDatum::ALL {
        for band in [GaussKrugerBand::Band3, GaussKrugerBand::Band6] {
            let (lo, hi) = band.china_zone_range();
            for zone in lo..=hi {
                let cm = band.central_meridian(zone);
                for with_zone_number in [true, false] {
                    let epsg = gauss_kruger_epsg(datum, band, zone, with_zone_number).unwrap();
                    let crs = Crs::parse_epsg_with(&ctx, epsg).unwrap();
                    let expected = match (band, with_zone_number) {
                        (GaussKrugerBand::Band6, true) => {
                            format!("{} / Gauss-Kruger zone {zone}", datum.name())
                        }
                        (GaussKrugerBand::Band6, false) => {
                            format!("{} / Gauss-Kruger CM {cm:.0}E", datum.name())
                        }
                        (GaussKrugerBand::Band3, true) => {
                            format!("{} / 3-degree Gauss-Kruger zone {zone}", datum.name())
                        }
                        (GaussKrugerBand::Band3, false) => {
                            format!("{} / 3-degree Gauss-Kruger CM {cm:.0}E", datum.name())
                        }
                    };
                    assert_eq!(crs.name(), expected, "EPSG:{epsg} 名称不符");
                    assert!(crs.is_projected(), "EPSG:{epsg} 应为投影坐标系");

                    let identified = GaussKrugerZone::identify(&crs).expect("应能识别为中国标准带");
                    assert_eq!(identified.datum, datum);
                    assert_eq!(identified.band, band);
                    assert_eq!(identified.zone, zone);
                    assert_eq!(identified.with_zone_number, with_zone_number);
                    assert_eq!(identified.epsg, epsg);
                    assert_eq!(identified.central_meridian(), cm);
                    assert_eq!(
                        identified.false_easting(),
                        GaussKrugerBand::false_easting(zone, with_zone_number)
                    );
                    count += 1;
                }
            }
        }
    }
    // 3 个基准 × (11 + 21) 个带 × 2 种形式
    assert_eq!(count, 3 * (11 + 21) * 2);
    assert_eq!(count, 192);
}

#[test]
fn beijing_1954_and_xian_1980_samples() {
    let (pipeline, cache) = pipeline("old-datums");

    // 地理坐标系基准识别
    for (code, datum, name) in [
        (4214u32, ChinaDatum::Beijing1954, "Beijing 1954"),
        (4610u32, ChinaDatum::Xian1980, "Xian 1980"),
        (
            4490u32,
            ChinaDatum::Cgcs2000,
            "China Geodetic Coordinate System 2000",
        ),
    ] {
        let crs = Crs::from_epsg(code).unwrap();
        assert_eq!(crs.kind(), hgis_geom::CrsKind::Geographic);
        assert!(
            crs.name().contains(name),
            "EPSG:{code} name = {}",
            crs.name()
        );
        assert_eq!(ChinaDatum::from_epsg(code), Some(datum));
    }
    assert_eq!(ChinaDatum::from_epsg(4326), None);

    // 椭球参数
    let krass = ChinaDatum::Beijing1954.ellipsoid();
    assert_eq!(krass.a, 6_378_245.0);
    assert_close(
        krass.inverse_flattening(),
        298.3,
        1e-9,
        "克拉索夫斯基椭球 1/f",
    );
    let iag75 = ChinaDatum::Xian1980.ellipsoid();
    assert_eq!(iag75.a, 6_378_140.0);
    assert_close(iag75.inverse_flattening(), 298.257, 1e-9, "IAG 75 椭球 1/f");
    let cgcs = ChinaDatum::Cgcs2000.ellipsoid();
    assert_eq!(cgcs.a, 6_378_137.0);
    assert_close(
        cgcs.inverse_flattening(),
        298.257_222_101,
        1e-9,
        "CGCS2000 椭球 1/f",
    );

    // 6° 带样例：中央经线 117°E，纬度 40°N；3° 带样例：中央经线 108°E / 117°E，纬度 30°N
    let cases: &[(&str, f64, f64, f64, f64, &str)] = &[
        // (EPSG, 经度, 纬度, 期望东坐标, 期望北坐标, 说明)
        (
            "EPSG:21420",
            117.0,
            40.0,
            20_500_000.0,
            4_429_607.3678,
            "Beijing 1954 6° zone 20",
        ),
        (
            "EPSG:21460",
            117.0,
            40.0,
            500_000.0,
            4_429_607.3678,
            "Beijing 1954 6° CM 117E",
        ),
        (
            "EPSG:2334",
            117.0,
            40.0,
            20_500_000.0,
            4_429_531.0964,
            "Xian 1980 6° zone 20",
        ),
        (
            "EPSG:2345",
            117.0,
            40.0,
            500_000.0,
            4_429_531.0964,
            "Xian 1980 6° CM 117E",
        ),
        (
            "EPSG:2412",
            108.0,
            30.0,
            36_500_000.0,
            3_320_172.4067,
            "Beijing 1954 3° zone 36",
        ),
        (
            "EPSG:2436",
            117.0,
            30.0,
            500_000.0,
            3_320_172.4067,
            "Beijing 1954 3° CM 117E",
        ),
        (
            "EPSG:2363",
            117.0,
            30.0,
            39_500_000.0,
            3_320_114.9450,
            "Xian 1980 3° zone 39",
        ),
        (
            "EPSG:2384",
            117.0,
            30.0,
            500_000.0,
            3_320_114.9450,
            "Xian 1980 3° CM 117E",
        ),
    ];
    for &(epsg, lon, lat, expected_x, expected_y, label) in cases {
        let (out, warnings) = transform_one(&pipeline, "EPSG:4490", epsg, Coord::new(lon, lat));
        assert_close(out.x, expected_x, 1e-2, &format!("{label} 东坐标"));
        assert_close(out.y, expected_y, 1e-2, &format!("{label} 北坐标"));
        // 1954/1980 无网格、无七参数时 PROJ 只能做 ballpark 基准变换，必须给出警告
        assert!(
            warnings.contains(&TransformWarning::BallparkTransformation),
            "{label} 应提示 BallparkTransformation，实际 {warnings:?}"
        );
    }

    // 投影间直接变换（同基准）：带号版 → 中央经线版，仅去带号前缀；同基准投影换算精确、无警告
    let (out, warnings) = transform_one(
        &pipeline,
        "EPSG:21420",
        "EPSG:21460",
        Coord::new(20_448_687.9970, 4_418_676.1496),
    );
    assert_close(out.x, 448_687.9970, 1e-2, "21420 → 21460 东坐标");
    assert_close(out.y, 4_418_676.1496, 1e-2, "21420 → 21460 北坐标");
    assert!(
        warnings.is_empty(),
        "同基准投影换算不应有警告: {warnings:?}"
    );

    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn zone_auto_detection() {
    let band6 = GaussKrugerBand::Band6;
    let band3 = GaussKrugerBand::Band3;

    // 1) 由经度自动判定带号（含边界口径：边界经度归东侧带）
    assert_eq!(band6.zone_from_longitude(116.4), Some(20));
    assert_eq!(band3.zone_from_longitude(116.4), Some(39));
    assert_eq!(band6.central_meridian(20), 117.0);
    assert_eq!(band3.central_meridian(39), 117.0);
    assert_eq!(band6.zone_from_longitude(75.0), Some(13));
    assert_eq!(band6.zone_from_longitude(135.0), Some(23));
    assert_eq!(band6.zone_from_longitude(114.0), Some(20)); // [114, 120) → 20
    assert_eq!(band6.zone_from_longitude(78.0), Some(14)); // [78, 84) → 14
    assert_eq!(band3.zone_from_longitude(114.0), Some(38)); // [112.5, 115.5) → 38
    assert_eq!(band3.zone_from_longitude(73.5), Some(25)); // [73.5, 76.5) → 25
    assert_eq!(band3.zone_from_longitude(75.0), Some(25));
    assert_eq!(band3.zone_from_longitude(135.0), Some(45));
    assert_eq!(band6.zone_from_longitude(73.0), Some(13)); // [72, 78) → 13
    assert_eq!(band6.zone_from_longitude(200.0), None);
    assert_eq!(band6.zone_from_longitude(f64::NAN), None);

    // 2) 由东坐标自动识别带号（带号版东坐标 = 带号×1e6 + 500000 ± 偏移）
    assert_eq!(band6.zone_from_easting(20_448_688.8557), Some(20));
    assert_eq!(band6.zone_from_easting(13_500_000.0), Some(13));
    assert_eq!(band6.zone_from_easting(23_500_000.0), Some(23));
    assert_eq!(band3.zone_from_easting(39_448_688.8557), Some(39));
    assert_eq!(band3.zone_from_easting(25_500_000.0), Some(25));
    assert_eq!(band3.zone_from_easting(45_500_000.0), Some(45));

    // 中央经线版（约 500 000）不带带号前缀 → 不识别
    assert_eq!(band6.zone_from_easting(500_000.0), None);
    assert_eq!(band3.zone_from_easting(448_688.8557), None);
    // 超出中国标准带号范围 → 不识别
    assert_eq!(band6.zone_from_easting(24_500_000.0), None);
    assert_eq!(band6.zone_from_easting(12_500_000.0), None);
    assert_eq!(band3.zone_from_easting(24_500_000.0), None);
    assert_eq!(band3.zone_from_easting(46_500_000.0), None);

    // 3) 剥离带号 → (带号, 本地东坐标, 中央经线)
    let (zone, local_x, cm) = normalize_zone_easting(20_448_688.8557, band6).unwrap();
    assert_eq!(zone, 20);
    assert_close(local_x, 448_688.8557, 1e-6, "去带号东坐标");
    assert_eq!(cm, 117.0);
    assert_eq!(band6.strip_zone_number(500_000.0), None);

    // 4) 真实变换结果与自动识别一致：北京 116.4°E → 6° zone 20 / 3° zone 39
    let (pipeline, cache) = pipeline("detect");
    let (out6, _) = transform_one(&pipeline, "EPSG:4490", "EPSG:4498", Coord::new(116.4, 39.9));
    let detected6 = band6.zone_from_easting(out6.x).unwrap();
    assert_eq!(detected6, band6.zone_from_longitude(116.4).unwrap());
    assert_eq!(detected6, 20);

    let (out3, _) = transform_one(&pipeline, "EPSG:4490", "EPSG:4527", Coord::new(116.4, 39.9));
    let detected3 = band3.zone_from_easting(out3.x).unwrap();
    assert_eq!(detected3, band3.zone_from_longitude(116.4).unwrap());
    assert_eq!(detected3, 39);
    let _ = std::fs::remove_dir_all(cache);

    // 5) 中央经线 → 带号（反查）
    assert_eq!(band6.zone_from_central_meridian(117.0), Some(20));
    assert_eq!(band3.zone_from_central_meridian(117.0), Some(39));
    assert_eq!(band6.zone_from_central_meridian(117.5), None);
    assert_eq!(band3.zone_from_central_meridian(114.5), None);
}

#[test]
fn datum_transform_conventions() {
    let (pipeline, cache) = pipeline("datum");

    // 1) 1954/1980 → CGCS2000：无网格、无七参数时 PROJ 只有 ballpark（坐标原样通过 + 警告）
    for (source, target) in [
        ("EPSG:4214", "EPSG:4490"),
        ("EPSG:4610", "EPSG:4490"),
        ("EPSG:4214", "EPSG:4610"),
    ] {
        let (out, warnings) = transform_one(&pipeline, source, target, Coord::new(116.4, 39.9));
        assert_close(out.x, 116.4, 1e-12, &format!("{source}->{target} 经度"));
        assert_close(out.y, 39.9, 1e-12, &format!("{source}->{target} 纬度"));
        assert_eq!(warnings, vec![TransformWarning::BallparkTransformation]);
        let info = pipeline.transform_info(source, target).unwrap();
        assert!(info.ballpark);
        assert!(
            info.warnings
                .contains(&TransformWarning::BallparkTransformation)
        );
    }

    // 2) CGCS2000 ↔ WGS84：PROJ 无官方转换，按 ballpark（零偏移）处理，坐标不变并带警告
    for (source, target) in [("EPSG:4490", "EPSG:4326"), ("EPSG:4326", "EPSG:4490")] {
        let (out, warnings) = transform_one(&pipeline, source, target, Coord::new(116.4, 39.9));
        assert_close(out.x, 116.4, 1e-12, &format!("{source}->{target} 经度"));
        assert_close(out.y, 39.9, 1e-12, &format!("{source}->{target} 纬度"));
        assert!(warnings.contains(&TransformWarning::BallparkTransformation));
    }

    // 3) 七参数：北京 1954 → WGS 84 走 Helmert（非 ballpark、无警告、坐标发生米级平移）
    let bj54_params = SevenParameter {
        dx: -12.9,
        dy: 113.5,
        dz: -36.1,
        rx_arcsec: 0.4,
        ry_arcsec: -0.2,
        rz_arcsec: 0.7,
        scale_ppm: 0.0,
    };
    let bj54 = bj54_params.to_proj_string(ChinaDatum::Beijing1954);
    assert_eq!(
        bj54,
        "+proj=longlat +ellps=krass +towgs84=-12.9,113.5,-36.1,0.4,-0.2,0.7,0 +no_defs +type=crs"
    );
    let info = pipeline.transform_info(&bj54, "EPSG:4326").unwrap();
    assert!(!info.ballpark, "七参数到 WGS84 不应是 ballpark: {info:?}");
    assert!(
        info.warnings.is_empty(),
        "七参数到 WGS84 不应有警告: {info:?}"
    );
    let (out, warnings) = transform_one(&pipeline, &bj54, "EPSG:4326", Coord::new(116.4, 39.9));
    assert!(warnings.is_empty(), "warnings = {warnings:?}");
    assert_close(out.x, 116.399_821_809_3, 1e-9, "北京 1954 七参数经度");
    assert_close(out.y, 39.899_229_005_0, 1e-9, "北京 1954 七参数纬度");
    // 平移量约 87 m（经向约 85.8 m、纬向约 15.2 m）
    let dx_m = (out.x - 116.4) * 111_320.0 * 39.9_f64.to_radians().cos();
    let dy_m = (out.y - 39.9) * 111_320.0;
    let shift = (dx_m * dx_m + dy_m * dy_m).sqrt();
    assert!((80.0..95.0).contains(&shift), "七参数平移量 = {shift} m");
    assert!(
        dx_m < 0.0 && dy_m < 0.0,
        "平移方向应为西南: dx={dx_m}, dy={dy_m}"
    );

    // 4) 七参数结果再经 WGS84 → CGCS2000（ballpark 零偏移）得到 CGCS2000 坐标
    let (cgcs_out, cgcs_warnings) = transform_one(&pipeline, "EPSG:4326", "EPSG:4490", out);
    assert!(cgcs_warnings.contains(&TransformWarning::BallparkTransformation));
    assert_close(cgcs_out.x, out.x, 1e-12, "WGS84→CGCS2000 经度不变");
    assert_close(cgcs_out.y, out.y, 1e-12, "WGS84→CGCS2000 纬度不变");

    // 5) 西安 1980 七参数样例
    let xian_params = SevenParameter {
        dx: -24.0,
        dy: 123.0,
        dz: 94.0,
        ..SevenParameter::ZERO
    };
    let xian = xian_params.to_proj_string(ChinaDatum::Xian1980);
    let (xian_out, xian_warnings) =
        transform_one(&pipeline, &xian, "EPSG:4326", Coord::new(116.4, 39.9));
    assert!(xian_warnings.is_empty());
    assert_close(xian_out.x, 116.399_611_870_1, 1e-9, "西安 1980 七参数经度");
    assert_close(xian_out.y, 39.899_951_120_0, 1e-9, "西安 1980 七参数纬度");

    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn local_coordinate_system_sample() {
    let (pipeline, cache) = pipeline("local");

    // 样例：某地方独立坐标系 —— CGCS2000 椭球、中央经线 114°30′E、东偏移 500 000 m
    let local = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 114.5).unwrap();
    assert_eq!(
        local.to_proj_string(),
        "+proj=tmerc +lat_0=0 +lon_0=114.5 +k=1 +x_0=500000 +y_0=0 +ellps=GRS80 +units=m +no_defs +type=crs"
    );
    let crs = local.to_crs().unwrap();
    assert!(crs.is_projected());
    assert_eq!(crs.epsg(), None, "地方坐标系没有 EPSG 代码");
    assert!(GaussKrugerZone::identify(&crs).is_none());

    // 中央经线上的点 → 东坐标 = 东偏移，且同椭球变换无警告
    let (out, warnings) = transform_one(
        &pipeline,
        "EPSG:4490",
        &local.to_proj_string(),
        Coord::new(114.5, 30.0),
    );
    assert_close(out.x, 500_000.0, 1e-3, "地方坐标系中央经线东坐标");
    assert_close(out.y, 3_320_113.3978, 1e-2, "地方坐标系中央经线北坐标");
    assert!(
        warnings.is_empty(),
        "同椭球地方坐标系不应有警告: {warnings:?}"
    );

    // 偏离中央经线 0.1° 的点：东坐标 ≈ 500 000 + 9 600 m，往返精度 < 1e-9°
    let (off, _) = transform_one(
        &pipeline,
        "EPSG:4490",
        &local.to_proj_string(),
        Coord::new(114.6, 30.2),
    );
    let delta = off.x - 500_000.0;
    assert!(
        (9_000.0..10_500.0).contains(&delta),
        "0.1° 经差对应的东向偏移 = {delta} m"
    );
    let (back, back_warnings) = transform_one(&pipeline, &local.to_proj_string(), "EPSG:4490", off);
    assert_close(back.x, 114.6, 1e-9, "地方坐标系经度往返");
    assert_close(back.y, 30.2, 1e-9, "地方坐标系纬度往返");
    assert!(back_warnings.is_empty());

    // 地方坐标东坐标约 50 万，不会被误判为带号版
    assert_eq!(GaussKrugerBand::Band6.zone_from_easting(off.x), None);
    assert_eq!(GaussKrugerBand::Band3.zone_from_easting(off.x), None);

    // 自定义东偏移（如城建坐标常用 400 000）与北偏移
    let custom = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 114.5)
        .unwrap()
        .with_false_easting(400_000.0)
        .with_false_northing(1_000.0);
    let (custom_out, _) = transform_one(
        &pipeline,
        "EPSG:4490",
        &custom.to_proj_string(),
        Coord::new(114.5, 30.0),
    );
    assert_close(custom_out.x, 400_000.0, 1e-3, "自定义东偏移");
    assert_close(custom_out.y, 3_320_113.3978 + 1_000.0, 1e-2, "自定义北偏移");

    // 标准中央经线 + 标准偏移可映射回标准带；非标准中央经线（114.5°E）不能
    assert!(local.standard_zone(GaussKrugerBand::Band3).is_none());
    assert!(local.standard_zone(GaussKrugerBand::Band6).is_none());
    let standard = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 114.0).unwrap();
    assert_eq!(
        standard.standard_zone(GaussKrugerBand::Band3).unwrap().epsg,
        4547
    );
    // 114°E 不是 6° 带的中央经线（6° 带中央经线为 111°E / 117°E）
    assert!(standard.standard_zone(GaussKrugerBand::Band6).is_none());
    let standard6 = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 117.0).unwrap();
    assert_eq!(
        standard6
            .standard_zone(GaussKrugerBand::Band6)
            .unwrap()
            .epsg,
        4509
    );
    assert_eq!(
        standard6
            .standard_zone(GaussKrugerBand::Band3)
            .unwrap()
            .epsg,
        4548
    );

    // 参数校验
    assert!(LocalGaussKruger::new(ChinaDatum::Cgcs2000, 181.0).is_err());
    assert!(LocalGaussKruger::new(ChinaDatum::Cgcs2000, f64::NAN).is_err());
    let bad_scale = LocalGaussKruger::new(ChinaDatum::Cgcs2000, 114.0)
        .unwrap()
        .with_scale_factor(0.0);
    assert!(bad_scale.to_crs().is_err());

    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn invalid_zone_inputs_are_rejected_with_readable_errors() {
    let err =
        gauss_kruger_epsg(ChinaDatum::Cgcs2000, GaussKrugerBand::Band6, 24, true).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("24"), "text = {text}");
    assert!(text.contains("13..=23"), "text = {text}");
    assert!(text.contains("6°"), "text = {text}");

    let err =
        gauss_kruger_epsg(ChinaDatum::Xian1980, GaussKrugerBand::Band3, 24, false).unwrap_err();
    assert!(err.to_string().contains("25..=45"), "{err}");

    assert!(
        GaussKrugerZone::new(ChinaDatum::Beijing1954, GaussKrugerBand::Band6, 13, false).is_ok()
    );
    assert!(GaussKrugerZone::from_epsg(4326).is_none());
    assert!(GaussKrugerZone::from_epsg(0).is_none());

    // 七参数非有限值拒绝
    let bad = SevenParameter {
        dx: f64::NAN,
        ..SevenParameter::ZERO
    };
    assert!(bad.to_crs(ChinaDatum::Beijing1954).is_err());
}
