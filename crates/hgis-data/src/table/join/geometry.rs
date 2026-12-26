//! 一对多连接按左表行号展开几何。行视图只能返回二维几何，直接复制列缓冲以保留 Z/M。
use crate::model::{
    BitmapBuilder, CoordBuffer, GeometryArray, LineStringArray, MultiLineStringArray,
    MultiPointArray, MultiPolygonArray, PointArray, PolygonArray,
};
use crate::{DataError, Result};

/// 将父级索引替换为对应子级索引，返回从零开始的输出偏移，支持重复行和空部件。
fn descend(indices: &mut Vec<usize>, offsets: &[i32]) -> Result<Vec<i32>> {
    let mut children = Vec::new();
    let mut out = Vec::with_capacity(indices.len() + 1);
    out.push(0);
    for &i in indices.iter() {
        let range = offsets[i] as usize..offsets[i + 1] as usize;
        out.push(
            i32::try_from(children.len() + range.len())
                .map_err(|_| DataError::InvalidGeometry("连接结果几何偏移超出 i32 范围".into()))?,
        );
        children.extend(range);
    }
    *indices = children;
    Ok(out)
}

/// 按坐标索引复制所有分量，保留原维度和顺序。
fn gather(coords: &CoordBuffer, indices: &[usize]) -> Result<CoordBuffer> {
    let stride = coords.dim().dimension();
    let mut values = Vec::with_capacity(indices.len() * stride);
    for &i in indices {
        values.extend_from_slice(&coords.raw()[i * stride..(i + 1) * stride]);
    }
    CoordBuffer::new(values, coords.dim())
}

/// 按连接生成的左表行号展开有效位、嵌套偏移与坐标；切片偏移只在最外层应用。
pub(super) fn expand(source: &GeometryArray, rows: &[usize]) -> Result<GeometryArray> {
    use GeometryArray::*;
    let mut valid = BitmapBuilder::with_capacity(rows.len());
    valid.extend_bools(rows.iter().map(|&i| !source.is_null(i)));
    let valid = valid.finish();
    let shifted = |offset: usize| rows.iter().map(|i| i + offset).collect::<Vec<_>>();
    Ok(match source {
        Point(a) => Point(PointArray::new(
            gather(a.coords(), &shifted(a.offset()))?,
            valid,
        )?),
        LineString(a) => {
            let mut ids = shifted(a.offset());
            let lines = descend(&mut ids, a.offsets())?;
            LineString(LineStringArray::new(
                gather(a.coords(), &ids)?,
                lines,
                valid,
            )?)
        }
        MultiPoint(a) => {
            let mut ids = shifted(a.offset());
            let geoms = descend(&mut ids, a.geom_offsets())?;
            MultiPoint(MultiPointArray::new(
                gather(a.coords(), &ids)?,
                geoms,
                valid,
            )?)
        }
        Polygon(a) => {
            let mut ids = shifted(a.offset());
            let geoms = descend(&mut ids, a.geom_offsets())?;
            let rings = descend(&mut ids, a.ring_offsets())?;
            Polygon(PolygonArray::new(
                gather(a.coords(), &ids)?,
                rings,
                geoms,
                valid,
            )?)
        }
        MultiLineString(a) => {
            let mut ids = shifted(a.offset());
            let geoms = descend(&mut ids, a.geom_offsets())?;
            let lines = descend(&mut ids, a.line_offsets())?;
            MultiLineString(MultiLineStringArray::new(
                gather(a.coords(), &ids)?,
                lines,
                geoms,
                valid,
            )?)
        }
        MultiPolygon(a) => {
            let mut ids = shifted(a.offset());
            let geoms = descend(&mut ids, a.geom_offsets())?;
            let polys = descend(&mut ids, a.poly_offsets())?;
            let rings = descend(&mut ids, a.ring_offsets())?;
            MultiPolygon(MultiPolygonArray::new(
                gather(a.coords(), &ids)?,
                rings,
                polys,
                geoms,
                valid,
            )?)
        }
    })
}
