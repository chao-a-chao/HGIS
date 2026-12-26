use super::*;
use crate::FeatureLayer;

/// 核对保存格式和图层读回结果，保留小数像素及非预乘透明度。
#[test]
fn symbol_layer_round_trip() {
    for json in [
        r#"{"type":"point","color":[0.1,0.2,0.9,0.4],"size":7.5}"#,
        r#"{"type":"line","color":[0.9,0.2,0.1,1.0],"width":2.25}"#,
        r#"{"type":"polygon","fill":[0.0,0.4,1.0,0.0]}"#,
    ] {
        let spec: SymbolSpec = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), json);
        let mut layer = FeatureLayer::new(1, "测试").unwrap();
        layer.symbol = Some(spec);
        let saved = serde_json::to_vec(&layer).unwrap();
        assert_eq!(
            serde_json::from_slice::<FeatureLayer>(&saved).unwrap(),
            layer
        );
    }
}

/// 旧图层不含符号时，按数据源类型选择默认样式，多部件沿用单部件样式。
#[test]
fn symbol_defaults_for_legacy_layers() {
    use GeoArrowType::*;
    let saved = serde_json::to_value(FeatureLayer::new(1, "旧图层").unwrap()).unwrap();
    assert!(saved.get("symbol").is_none());
    let layer: FeatureLayer = serde_json::from_value(saved).unwrap();
    for (single, multi, expected) in [
        (
            Point,
            MultiPoint,
            SingleSymbol::Point {
                color: [0.2, 0.4, 0.8, 1.0],
                size: 8.0,
            },
        ),
        (
            LineString,
            MultiLineString,
            SingleSymbol::Line {
                color: [0.2, 0.4, 0.8, 1.0],
                width: 2.0,
            },
        ),
        (
            Polygon,
            MultiPolygon,
            SingleSymbol::Polygon {
                fill: [0.2, 0.4, 0.8, 0.5],
            },
        ),
    ] {
        assert_eq!(layer.symbol_for(single).single(), expected);
        assert_eq!(layer.symbol_for(multi), layer.symbol_for(single));
    }
}

/// 非法参数不能通过读取或直接构造进入图层。
#[test]
fn symbol_rejects_invalid_parameters() {
    for json in [
        r#"{"type":"point","color":[0,0,0,1],"size":0}"#,
        r#"{"type":"line","color":[0,0,0,1],"width":-1}"#,
        r#"{"type":"polygon","fill":[0,0,0,1.1]}"#,
        r#"{"type":"polygon","fill":[0,0,0,1],"outline":true}"#,
    ] {
        assert!(serde_json::from_str::<SymbolSpec>(json).is_err());
    }
    assert!(
        SymbolSpec::try_from(SingleSymbol::Point {
            color: [f32::NAN; 4],
            size: 1.0
        })
        .is_err()
    );
    assert!(
        SymbolSpec::try_from(SingleSymbol::Line {
            color: [1.0; 4],
            width: f32::INFINITY
        })
        .is_err()
    );
}
