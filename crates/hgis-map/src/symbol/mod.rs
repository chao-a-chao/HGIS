//! 单一符号（T1010）：同一图层的所有要素共用一份样式。
//! 与 T0033 一致，颜色为非预乘 RGBA，尺寸为物理像素。线使用实线、Miter 连接和 Butt 端点。

use hgis_core::{HgisError, Result};
use hgis_geom::GeoArrowType;
use serde::{Deserialize, Serialize};

/// 可编辑的符号参数。通过 [`SymbolSpec::try_from`] 校验后保存到图层。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SingleSymbol {
    /// 纯色圆点，size 为直径。
    Point { color: [f32; 4], size: f32 },
    /// 纯色折线，width 为全宽。
    Line { color: [f32; 4], width: f32 },
    /// 纯色面填充，保留几何内洞。
    Polygon { fill: [f32; 4] },
}

/// 可持久化的单一符号。读取与编程构造共用校验，避免无效样式进入渲染缓存。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SingleSymbol")]
pub struct SymbolSpec(SingleSymbol);

impl TryFrom<SingleSymbol> for SymbolSpec {
    type Error = HgisError;

    /// 校验非预乘颜色及像素尺寸，成功返回可保存的符号，否则返回参数错误。
    fn try_from(symbol: SingleSymbol) -> Result<Self> {
        let (rgba, pixels) = match symbol {
            SingleSymbol::Point { color, size } => (color, Some(size)),
            SingleSymbol::Line { color, width } => (color, Some(width)),
            SingleSymbol::Polygon { fill } => (fill, None),
        };
        if !rgba.iter().all(|value| (0.0..=1.0).contains(value)) {
            return Err(HgisError::InvalidInput(
                "符号 RGBA 分量必须在 0 到 1 之间".into(),
            ));
        }
        if pixels.is_some_and(|value| !value.is_finite() || value <= 0.0) {
            return Err(HgisError::InvalidInput("点直径或线宽必须为有限正数".into()));
        }
        Ok(Self(symbol))
    }
}

impl SymbolSpec {
    /// 按数据源几何类型返回默认蓝色样式，多部件与对应单部件共用默认值。
    pub fn default_for(geometry: GeoArrowType) -> Self {
        let color = [0.2, 0.4, 0.8, 1.0];
        Self(match geometry {
            GeoArrowType::Point | GeoArrowType::MultiPoint => {
                SingleSymbol::Point { color, size: 8.0 }
            }
            GeoArrowType::LineString | GeoArrowType::MultiLineString => {
                SingleSymbol::Line { color, width: 2.0 }
            }
            GeoArrowType::Polygon | GeoArrowType::MultiPolygon => SingleSymbol::Polygon {
                fill: [0.2, 0.4, 0.8, 0.5],
            },
        })
    }

    /// 返回已校验的单一符号参数副本，供场景编译使用。
    pub fn single(self) -> SingleSymbol {
        self.0
    }
}

#[cfg(test)]
mod tests;
