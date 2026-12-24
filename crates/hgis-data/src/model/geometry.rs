//! GeoArrow 几何数组（列式：交错坐标缓冲 + 偏移缓冲 + 有效性位图）。
//!
//! - [`CoordDim`] / [`CoordBuffer`]：交错 f64 坐标（支持 XY / XYZ / XYM / XYZM）；
//! - 六种几何数组：[`PointArray`]、[`LineStringArray`]、[`PolygonArray`]、
//!   [`MultiPointArray`]、[`MultiLineStringArray`]、[`MultiPolygonArray`]，
//!   统一由 [`GeometryArray`] 枚举承载；
//! - 所有数组的 `slice` 为零拷贝（共享 `Arc` 缓冲，仅调整元素偏移）；
//! - 构建器：[`PointArrayBuilder`] 等专用构建器与统一入口 [`GeometryArrayBuilder`]。

use std::sync::Arc;

use hgis_geom::{
    Coord, Extent, GeoArrowType, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon,
    Point, Polygon,
};
use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DataError, Result};
use crate::model::bitmap::{Bitmap, BitmapBuilder};

/// 坐标维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordDim {
    /// X/Y（2 维）。
    Xy,
    /// X/Y/Z（3 维）。
    Xyz,
    /// X/Y/M（3 维）。
    Xym,
    /// X/Y/Z/M（4 维）。
    Xyzm,
}

impl CoordDim {
    /// 每个坐标占用的 f64 数量（步长）。
    pub const fn dimension(self) -> usize {
        match self {
            Self::Xy => 2,
            Self::Xyz | Self::Xym => 3,
            Self::Xyzm => 4,
        }
    }

    /// 是否包含 Z。
    pub const fn has_z(self) -> bool {
        matches!(self, Self::Xyz | Self::Xyzm)
    }

    /// 是否包含 M。
    pub const fn has_m(self) -> bool {
        matches!(self, Self::Xym | Self::Xyzm)
    }

    /// 名称。
    pub const fn name(self) -> &'static str {
        match self {
            Self::Xy => "xy",
            Self::Xyz => "xyz",
            Self::Xym => "xym",
            Self::Xyzm => "xyzm",
        }
    }
}

/// 交错坐标缓冲（`[x0, y0, (z0), (m0), x1, y1, ...]`）。
#[derive(Debug, Clone)]
pub struct CoordBuffer {
    data: Arc<[f64]>,
    dim: CoordDim,
}

impl CoordBuffer {
    /// 由原始 f64 数据构造并校验长度可被维度整除。
    pub fn new(data: Vec<f64>, dim: CoordDim) -> Result<Self> {
        if data.len() % dim.dimension() != 0 {
            return Err(DataError::InvalidGeometry(format!(
                "坐标缓冲长度 {} 不是维度 {} 的整数倍",
                data.len(),
                dim.dimension()
            )));
        }
        Ok(Self {
            data: Arc::from(data),
            dim,
        })
    }

    /// 由二维坐标序列构造（XY）。
    pub fn from_coords(coords: &[Coord]) -> Self {
        let mut data = Vec::with_capacity(coords.len() * 2);
        for coord in coords {
            data.push(coord.x);
            data.push(coord.y);
        }
        Self {
            data: Arc::from(data),
            dim: CoordDim::Xy,
        }
    }

    /// 坐标数量。
    pub fn len(&self) -> usize {
        self.data.len() / self.dim.dimension()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// 坐标维度。
    pub fn dim(&self) -> CoordDim {
        self.dim
    }

    /// 原始交错数据。
    pub fn raw(&self) -> &[f64] {
        &self.data
    }

    /// 第 `index` 个坐标的 X/Y（越界 panic）。
    pub fn coord(&self, index: usize) -> Coord {
        let stride = self.dim.dimension();
        let base = index * stride;
        assert!(
            base + 1 < self.data.len(),
            "坐标下标越界: {index} >= {}",
            self.len()
        );
        Coord::new(self.data[base], self.data[base + 1])
    }

    /// 第 `index` 个坐标的 Z（无 Z 维度返回 `None`）。
    pub fn z(&self, index: usize) -> Option<f64> {
        if !self.dim.has_z() {
            return None;
        }
        let base = index * self.dim.dimension();
        assert!(base + 2 < self.data.len(), "坐标下标越界: {index}");
        Some(self.data[base + 2])
    }

    /// 第 `index` 个坐标的 M（无 M 维度返回 `None`）。
    pub fn m(&self, index: usize) -> Option<f64> {
        if !self.dim.has_m() {
            return None;
        }
        let base = index * self.dim.dimension();
        let offset = match self.dim {
            CoordDim::Xym => 2,
            CoordDim::Xyzm => 3,
            _ => return None,
        };
        assert!(base + offset < self.data.len(), "坐标下标越界: {index}");
        Some(self.data[base + offset])
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.data.len() * std::mem::size_of::<f64>()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.dim == other.dim && Arc::ptr_eq(&self.data, &other.data)
    }
}

#[derive(Serialize, Deserialize)]
struct CoordBufferRepr {
    dim: CoordDim,
    data: Vec<f64>,
}

impl Serialize for CoordBuffer {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        CoordBufferRepr {
            dim: self.dim,
            data: self.data.to_vec(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CoordBuffer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let repr = CoordBufferRepr::deserialize(deserializer)?;
        CoordBuffer::new(repr.data, repr.dim).map_err(D::Error::custom)
    }
}

/// 坐标缓冲构建器。
#[derive(Debug, Clone)]
pub struct CoordBufferBuilder {
    data: Vec<f64>,
    dim: CoordDim,
}

impl CoordBufferBuilder {
    /// 以指定维度创建空构建器。
    pub fn new(dim: CoordDim) -> Self {
        Self {
            data: Vec::new(),
            dim,
        }
    }

    /// 预留 `coord_capacity` 个坐标的容量。
    pub fn with_capacity(dim: CoordDim, coord_capacity: usize) -> Self {
        Self {
            data: Vec::with_capacity(coord_capacity * dim.dimension()),
            dim,
        }
    }

    /// 维度。
    pub fn dim(&self) -> CoordDim {
        self.dim
    }

    /// 已追加的坐标数量。
    pub fn len(&self) -> usize {
        self.data.len() / self.dim.dimension()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// 追加一个二维坐标（Z/M 槽位填 0）。
    pub fn push(&mut self, coord: Coord) {
        self.data.push(coord.x);
        self.data.push(coord.y);
        for _ in 2..self.dim.dimension() {
            self.data.push(0.0);
        }
    }

    /// 追加一个坐标并指定 Z / M（按当前维度取用对应值，缺省填 0）。
    pub fn push_zm(&mut self, coord: Coord, z: Option<f64>, m: Option<f64>) {
        self.data.push(coord.x);
        self.data.push(coord.y);
        if self.dim.has_z() {
            self.data.push(z.unwrap_or(0.0));
        }
        if self.dim.has_m() {
            self.data.push(m.unwrap_or(0.0));
        }
    }

    /// 追加坐标序列。
    pub fn extend_coords(&mut self, coords: &[Coord]) {
        for &coord in coords {
            self.push(coord);
        }
    }

    /// 完成构造。
    pub fn finish(self) -> CoordBuffer {
        CoordBuffer {
            data: Arc::from(self.data),
            dim: self.dim,
        }
    }
}

fn geometry_type_of(geometry: &Geometry) -> GeoArrowType {
    match geometry {
        Geometry::Point(_) => GeoArrowType::Point,
        Geometry::LineString(_) => GeoArrowType::LineString,
        Geometry::Polygon(_) => GeoArrowType::Polygon,
        Geometry::MultiPoint(_) => GeoArrowType::MultiPoint,
        Geometry::MultiLineString(_) => GeoArrowType::MultiLineString,
        Geometry::MultiPolygon(_) => GeoArrowType::MultiPolygon,
    }
}

fn push_offset(offsets: &mut Vec<i32>, value: usize, overflow: &mut bool) {
    if value > i32::MAX as usize {
        *overflow = true;
        offsets.push(i32::MAX);
    } else {
        offsets.push(value as i32);
    }
}

fn check_monotonic(offsets: &[i32], limit: usize, label: &str) -> Result<()> {
    if offsets.is_empty() {
        return Err(DataError::InvalidGeometry(format!("{label} 偏移为空")));
    }
    if offsets[0] != 0 {
        return Err(DataError::InvalidGeometry(format!(
            "{label} 偏移首项应为 0，实际 {}",
            offsets[0]
        )));
    }
    let mut previous = 0i32;
    for &value in offsets {
        if value < previous {
            return Err(DataError::InvalidGeometry(format!(
                "{label} 偏移非单调递增: {previous} -> {value}"
            )));
        }
        if value as usize > limit {
            return Err(DataError::InvalidGeometry(format!(
                "{label} 偏移 {value} 超出上限 {limit}"
            )));
        }
        previous = value;
    }
    Ok(())
}

fn validate_finite(coords: &CoordBuffer) -> Result<()> {
    if let Some(&value) = coords.raw().iter().find(|value| !value.is_finite()) {
        return Err(DataError::InvalidGeometry(format!(
            "坐标缓冲包含非有限值: {value}"
        )));
    }
    Ok(())
}

fn validate_validity(validity: &Bitmap, len: usize) -> Result<()> {
    if validity.len() != len {
        return Err(DataError::InvalidGeometry(format!(
            "有效性位图长度 {} 与数组长度 {len} 不一致",
            validity.len()
        )));
    }
    Ok(())
}

fn include_coord(extent: &mut Option<Extent>, coord: Coord) {
    match extent {
        Some(extent) => extent.expand_to_include(coord),
        None => {
            if let Ok(single) = Extent::from_point(coord) {
                *extent = Some(single);
            }
        }
    }
}

fn include_range(extent: &mut Option<Extent>, coords: &CoordBuffer, start: usize, end: usize) {
    for index in start..end {
        include_coord(extent, coords.coord(index));
    }
}

fn extract_coords(coords: &CoordBuffer, start: usize, end: usize) -> Vec<Coord> {
    (start..end).map(|index| coords.coord(index)).collect()
}

fn extract_line(coords: &CoordBuffer, offsets: &[i32], index: usize) -> LineString {
    let start = offsets[index] as usize;
    let end = offsets[index + 1] as usize;
    LineString::new(extract_coords(coords, start, end))
}

// ---------------------------------------------------------------------------
// PointArray
// ---------------------------------------------------------------------------

/// 点数组：每个元素对应坐标缓冲中的一个坐标。
#[derive(Debug, Clone)]
pub struct PointArray {
    coords: CoordBuffer,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl PointArray {
    /// 由坐标缓冲与有效性位图构造（全数组）。
    pub fn new(coords: CoordBuffer, validity: Bitmap) -> Result<Self> {
        validate_finite(&coords)?;
        validate_validity(&validity, coords.len())?;
        let len = coords.len();
        Ok(Self {
            coords,
            validity,
            offset: 0,
            len,
        })
    }

    /// 由二维坐标序列构造（全部有效）。
    pub fn from_coords(coords: &[Coord]) -> Self {
        let buffer = CoordBuffer::from_coords(coords);
        let validity = Bitmap::new(coords.len(), true);
        let len = coords.len();
        Self {
            coords: buffer,
            validity,
            offset: 0,
            len,
        }
    }

    fn from_parts(coords: CoordBuffer, validity: Bitmap, offset: usize, len: usize) -> Self {
        Self {
            coords,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 第 `index` 个元素是否为空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(index < self.len, "点数组下标越界: {index} >= {}", self.len);
        !self.validity.get(index)
    }

    /// 当前切片对应的有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 完整坐标缓冲（切片共享）。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 第 `index` 个坐标（空值返回 `None`）。
    pub fn coord(&self, index: usize) -> Option<Coord> {
        assert!(index < self.len, "点数组下标越界: {index} >= {}", self.len);
        if self.validity.get(index) {
            Some(self.coords.coord(self.offset + index))
        } else {
            None
        }
    }

    /// 取第 `index` 个几何（空值返回 `None`）。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.coord(index)
            .map(|coord| Geometry::Point(Point::from_coord(coord)))
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "点数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len > self.coords.len() {
            return Err(DataError::InvalidGeometry(format!(
                "点数组范围越界: offset={}, len={}, 坐标数={}",
                self.offset,
                self.len,
                self.coords.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size() + self.validity.memory_size()
    }

    /// 是否与另一数组共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒（忽略空值）。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                include_coord(&mut extent, self.coords.coord(self.offset + index));
            }
        }
        extent
    }
}

/// 点数组构建器。
#[derive(Debug, Clone)]
pub struct PointArrayBuilder {
    coords: CoordBufferBuilder,
    validity: BitmapBuilder,
}

impl Default for PointArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PointArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            validity: BitmapBuilder::new(),
        }
    }

    /// 预留容量。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            coords: CoordBufferBuilder::with_capacity(CoordDim::Xy, capacity),
            validity: BitmapBuilder::with_capacity(capacity),
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.validity.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.validity.is_empty()
    }

    /// 追加点（占位坐标，标记为空值）。
    pub fn push_null(&mut self) {
        self.coords.push(Coord::new(0.0, 0.0));
        self.validity.push(false);
    }

    /// 追加一个坐标。
    pub fn push_coord(&mut self, coord: Coord) {
        self.coords.push(coord);
        self.validity.push(true);
    }

    /// 追加一个点（含 Z/M）。
    pub fn push_coord_zm(&mut self, coord: Coord, z: Option<f64>, m: Option<f64>) {
        self.coords.push_zm(coord, z, m);
        self.validity.push(true);
    }

    /// 追加点几何。
    pub fn push_point(&mut self, point: &Point) {
        self.push_coord(point.coord);
    }

    /// 完成构造。
    pub fn finish(self) -> PointArray {
        let len = self.validity.len();
        PointArray::from_parts(self.coords.finish(), self.validity.finish(), 0, len)
    }
}

// ---------------------------------------------------------------------------
// LineStringArray
// ---------------------------------------------------------------------------

/// 线数组：坐标缓冲 + 元素偏移（每个元素一条线）。
#[derive(Debug, Clone)]
pub struct LineStringArray {
    coords: CoordBuffer,
    offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl LineStringArray {
    /// 由坐标缓冲、偏移与有效性位图构造（全数组）。
    pub fn new(coords: CoordBuffer, offsets: Vec<i32>, validity: Bitmap) -> Result<Self> {
        validate_finite(&coords)?;
        check_monotonic(&offsets, coords.len(), "线数组")?;
        let len = offsets.len().saturating_sub(1);
        validate_validity(&validity, len)?;
        Ok(Self {
            coords,
            offsets: Arc::from(offsets),
            validity,
            offset: 0,
            len,
        })
    }

    fn from_parts(
        coords: CoordBuffer,
        offsets: Arc<[i32]>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            coords,
            offsets,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(index < self.len, "线数组下标越界: {index} >= {}", self.len);
        !self.validity.get(index)
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 坐标缓冲。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 原始偏移。
    pub fn offsets(&self) -> &[i32] {
        &self.offsets
    }

    /// 取第 `index` 条线（空值返回 `None`）。
    pub fn line(&self, index: usize) -> Option<LineString> {
        assert!(index < self.len, "线数组下标越界: {index} >= {}", self.len);
        if !self.validity.get(index) {
            return None;
        }
        Some(extract_line(
            &self.coords,
            &self.offsets,
            self.offset + index,
        ))
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 取第 `index` 个几何。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.line(index).map(Geometry::LineString)
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "线数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            offsets: Arc::clone(&self.offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        check_monotonic(&self.offsets, self.coords.len(), "线数组")?;
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len + 1 > self.offsets.len() {
            return Err(DataError::InvalidGeometry(format!(
                "线数组范围越界: offset={}, len={}, 偏移数={}",
                self.offset,
                self.len,
                self.offsets.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size()
            + self.offsets.len() * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && Arc::ptr_eq(&self.offsets, &other.offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                let element = self.offset + index;
                let start = self.offsets[element] as usize;
                let end = self.offsets[element + 1] as usize;
                include_range(&mut extent, &self.coords, start, end);
            }
        }
        extent
    }
}

/// 线数组构建器。
#[derive(Debug, Clone)]
pub struct LineStringArrayBuilder {
    coords: CoordBufferBuilder,
    offsets: Vec<i32>,
    validity: BitmapBuilder,
    len: usize,
    overflow: bool,
}

impl Default for LineStringArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl LineStringArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            offsets: vec![0],
            validity: BitmapBuilder::new(),
            len: 0,
            overflow: false,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        let current = self.coords.len();
        push_offset(&mut self.offsets, current, &mut self.overflow);
        self.validity.push(false);
        self.len += 1;
    }

    /// 追加一条线。
    pub fn push_line(&mut self, line: &LineString) {
        self.coords.extend_coords(&line.coords);
        let current = self.coords.len();
        push_offset(&mut self.offsets, current, &mut self.overflow);
        self.validity.push(true);
        self.len += 1;
    }

    /// 完成构造。
    pub fn finish(self) -> Result<LineStringArray> {
        if self.overflow {
            return Err(DataError::InvalidGeometry(
                "线数组坐标数量超过 i32 偏移上限".to_string(),
            ));
        }
        let len = self.len;
        Ok(LineStringArray::from_parts(
            self.coords.finish(),
            Arc::from(self.offsets),
            self.validity.finish(),
            0,
            len,
        ))
    }
}

// ---------------------------------------------------------------------------
// PolygonArray
// ---------------------------------------------------------------------------

/// 面数组：坐标缓冲 + 环偏移 + 几何偏移（`geom_offsets` 索引 `ring_offsets`）。
#[derive(Debug, Clone)]
pub struct PolygonArray {
    coords: CoordBuffer,
    ring_offsets: Arc<[i32]>,
    geom_offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

fn extract_polygon(
    coords: &CoordBuffer,
    ring_offsets: &[i32],
    geom_offsets: &[i32],
    element: usize,
) -> Polygon {
    let ring_start = geom_offsets[element] as usize;
    let ring_end = geom_offsets[element + 1] as usize;
    if ring_start == ring_end {
        return Polygon::empty();
    }
    let mut rings = (ring_start..ring_end).map(|ring| extract_line(coords, ring_offsets, ring));
    let exterior = rings.next().expect("已判断至少一个环");
    Polygon::with_interiors(exterior, rings.collect())
}

impl PolygonArray {
    /// 构造并校验。
    pub fn new(
        coords: CoordBuffer,
        ring_offsets: Vec<i32>,
        geom_offsets: Vec<i32>,
        validity: Bitmap,
    ) -> Result<Self> {
        validate_finite(&coords)?;
        check_monotonic(&ring_offsets, coords.len(), "面数组环偏移")?;
        let ring_count = ring_offsets.len().saturating_sub(1);
        check_monotonic(&geom_offsets, ring_count, "面数组几何偏移")?;
        if geom_offsets.last().copied().unwrap_or(0) as usize != ring_count {
            return Err(DataError::InvalidGeometry(
                "面数组几何偏移末项应等于环数量".to_string(),
            ));
        }
        let len = geom_offsets.len().saturating_sub(1);
        validate_validity(&validity, len)?;
        Ok(Self {
            coords,
            ring_offsets: Arc::from(ring_offsets),
            geom_offsets: Arc::from(geom_offsets),
            validity,
            offset: 0,
            len,
        })
    }

    fn from_parts(
        coords: CoordBuffer,
        ring_offsets: Arc<[i32]>,
        geom_offsets: Arc<[i32]>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            coords,
            ring_offsets,
            geom_offsets,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(index < self.len, "面数组下标越界: {index} >= {}", self.len);
        !self.validity.get(index)
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 坐标缓冲。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 环偏移。
    pub fn ring_offsets(&self) -> &[i32] {
        &self.ring_offsets
    }

    /// 几何偏移。
    pub fn geom_offsets(&self) -> &[i32] {
        &self.geom_offsets
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 取第 `index` 个面（空值返回 `None`）。
    pub fn polygon(&self, index: usize) -> Option<Polygon> {
        assert!(index < self.len, "面数组下标越界: {index} >= {}", self.len);
        if !self.validity.get(index) {
            return None;
        }
        Some(extract_polygon(
            &self.coords,
            &self.ring_offsets,
            &self.geom_offsets,
            self.offset + index,
        ))
    }

    /// 取第 `index` 个几何。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.polygon(index).map(Geometry::Polygon)
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "面数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            ring_offsets: Arc::clone(&self.ring_offsets),
            geom_offsets: Arc::clone(&self.geom_offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        check_monotonic(&self.ring_offsets, self.coords.len(), "面数组环偏移")?;
        let ring_count = self.ring_offsets.len().saturating_sub(1);
        check_monotonic(&self.geom_offsets, ring_count, "面数组几何偏移")?;
        if self.geom_offsets.last().copied().unwrap_or(0) as usize != ring_count {
            return Err(DataError::InvalidGeometry(
                "面数组几何偏移末项应等于环数量".to_string(),
            ));
        }
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len + 1 > self.geom_offsets.len() {
            return Err(DataError::InvalidGeometry(format!(
                "面数组范围越界: offset={}, len={}, 几何偏移数={}",
                self.offset,
                self.len,
                self.geom_offsets.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size()
            + (self.ring_offsets.len() + self.geom_offsets.len()) * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && Arc::ptr_eq(&self.ring_offsets, &other.ring_offsets)
            && Arc::ptr_eq(&self.geom_offsets, &other.geom_offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                let element = self.offset + index;
                let ring_start = self.geom_offsets[element] as usize;
                let ring_end = self.geom_offsets[element + 1] as usize;
                for ring in ring_start..ring_end {
                    let start = self.ring_offsets[ring] as usize;
                    let end = self.ring_offsets[ring + 1] as usize;
                    include_range(&mut extent, &self.coords, start, end);
                }
            }
        }
        extent
    }
}

/// 面数组构建器。
#[derive(Debug, Clone)]
pub struct PolygonArrayBuilder {
    coords: CoordBufferBuilder,
    ring_offsets: Vec<i32>,
    geom_offsets: Vec<i32>,
    validity: BitmapBuilder,
    len: usize,
    overflow: bool,
}

impl Default for PolygonArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PolygonArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            ring_offsets: vec![0],
            geom_offsets: vec![0],
            validity: BitmapBuilder::new(),
            len: 0,
            overflow: false,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        let rings = self.ring_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, rings, &mut self.overflow);
        self.validity.push(false);
        self.len += 1;
    }

    /// 追加一个面（外环 + 内环）。
    pub fn push_polygon(&mut self, polygon: &Polygon) {
        for ring in polygon.rings() {
            self.coords.extend_coords(&ring.coords);
            let current = self.coords.len();
            push_offset(&mut self.ring_offsets, current, &mut self.overflow);
        }
        let rings = self.ring_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, rings, &mut self.overflow);
        self.validity.push(true);
        self.len += 1;
    }

    /// 完成构造。
    pub fn finish(self) -> Result<PolygonArray> {
        if self.overflow {
            return Err(DataError::InvalidGeometry(
                "面数组坐标数量超过 i32 偏移上限".to_string(),
            ));
        }
        let len = self.len;
        Ok(PolygonArray::from_parts(
            self.coords.finish(),
            Arc::from(self.ring_offsets),
            Arc::from(self.geom_offsets),
            self.validity.finish(),
            0,
            len,
        ))
    }
}

// ---------------------------------------------------------------------------
// MultiPointArray
// ---------------------------------------------------------------------------

/// 多点数组：坐标缓冲 + 几何偏移。
#[derive(Debug, Clone)]
pub struct MultiPointArray {
    coords: CoordBuffer,
    geom_offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl MultiPointArray {
    /// 构造并校验。
    pub fn new(coords: CoordBuffer, geom_offsets: Vec<i32>, validity: Bitmap) -> Result<Self> {
        validate_finite(&coords)?;
        check_monotonic(&geom_offsets, coords.len(), "多点数组")?;
        let len = geom_offsets.len().saturating_sub(1);
        validate_validity(&validity, len)?;
        Ok(Self {
            coords,
            geom_offsets: Arc::from(geom_offsets),
            validity,
            offset: 0,
            len,
        })
    }

    fn from_parts(
        coords: CoordBuffer,
        geom_offsets: Arc<[i32]>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            coords,
            geom_offsets,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(
            index < self.len,
            "多点数组下标越界: {index} >= {}",
            self.len
        );
        !self.validity.get(index)
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 坐标缓冲。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 几何偏移。
    pub fn geom_offsets(&self) -> &[i32] {
        &self.geom_offsets
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 取第 `index` 个多点。
    pub fn multi_point(&self, index: usize) -> Option<MultiPoint> {
        assert!(
            index < self.len,
            "多点数组下标越界: {index} >= {}",
            self.len
        );
        if !self.validity.get(index) {
            return None;
        }
        let element = self.offset + index;
        let start = self.geom_offsets[element] as usize;
        let end = self.geom_offsets[element + 1] as usize;
        let points = (start..end)
            .map(|coord_index| Point::from_coord(self.coords.coord(coord_index)))
            .collect();
        Some(MultiPoint::new(points))
    }

    /// 取第 `index` 个几何。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.multi_point(index).map(Geometry::MultiPoint)
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "多点数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            geom_offsets: Arc::clone(&self.geom_offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        check_monotonic(&self.geom_offsets, self.coords.len(), "多点数组")?;
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len + 1 > self.geom_offsets.len() {
            return Err(DataError::InvalidGeometry(format!(
                "多点数组范围越界: offset={}, len={}, 偏移数={}",
                self.offset,
                self.len,
                self.geom_offsets.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size()
            + self.geom_offsets.len() * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && Arc::ptr_eq(&self.geom_offsets, &other.geom_offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                let element = self.offset + index;
                let start = self.geom_offsets[element] as usize;
                let end = self.geom_offsets[element + 1] as usize;
                include_range(&mut extent, &self.coords, start, end);
            }
        }
        extent
    }
}

/// 多点数组构建器。
#[derive(Debug, Clone)]
pub struct MultiPointArrayBuilder {
    coords: CoordBufferBuilder,
    geom_offsets: Vec<i32>,
    validity: BitmapBuilder,
    len: usize,
    overflow: bool,
}

impl Default for MultiPointArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiPointArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            geom_offsets: vec![0],
            validity: BitmapBuilder::new(),
            len: 0,
            overflow: false,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        let current = self.coords.len();
        push_offset(&mut self.geom_offsets, current, &mut self.overflow);
        self.validity.push(false);
        self.len += 1;
    }

    /// 追加多点。
    pub fn push_multi_point(&mut self, multi: &MultiPoint) {
        for point in &multi.points {
            self.coords.push(point.coord);
        }
        let current = self.coords.len();
        push_offset(&mut self.geom_offsets, current, &mut self.overflow);
        self.validity.push(true);
        self.len += 1;
    }

    /// 完成构造。
    pub fn finish(self) -> Result<MultiPointArray> {
        if self.overflow {
            return Err(DataError::InvalidGeometry(
                "多点数组坐标数量超过 i32 偏移上限".to_string(),
            ));
        }
        let len = self.len;
        Ok(MultiPointArray::from_parts(
            self.coords.finish(),
            Arc::from(self.geom_offsets),
            self.validity.finish(),
            0,
            len,
        ))
    }
}

// ---------------------------------------------------------------------------
// MultiLineStringArray
// ---------------------------------------------------------------------------

/// 多线数组：坐标缓冲 + 线偏移 + 几何偏移（`geom_offsets` 索引 `line_offsets`）。
#[derive(Debug, Clone)]
pub struct MultiLineStringArray {
    coords: CoordBuffer,
    line_offsets: Arc<[i32]>,
    geom_offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl MultiLineStringArray {
    /// 构造并校验。
    pub fn new(
        coords: CoordBuffer,
        line_offsets: Vec<i32>,
        geom_offsets: Vec<i32>,
        validity: Bitmap,
    ) -> Result<Self> {
        validate_finite(&coords)?;
        check_monotonic(&line_offsets, coords.len(), "多线数组线偏移")?;
        let line_count = line_offsets.len().saturating_sub(1);
        check_monotonic(&geom_offsets, line_count, "多线数组几何偏移")?;
        if geom_offsets.last().copied().unwrap_or(0) as usize != line_count {
            return Err(DataError::InvalidGeometry(
                "多线数组几何偏移末项应等于线数量".to_string(),
            ));
        }
        let len = geom_offsets.len().saturating_sub(1);
        validate_validity(&validity, len)?;
        Ok(Self {
            coords,
            line_offsets: Arc::from(line_offsets),
            geom_offsets: Arc::from(geom_offsets),
            validity,
            offset: 0,
            len,
        })
    }

    fn from_parts(
        coords: CoordBuffer,
        line_offsets: Arc<[i32]>,
        geom_offsets: Arc<[i32]>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            coords,
            line_offsets,
            geom_offsets,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(
            index < self.len,
            "多线数组下标越界: {index} >= {}",
            self.len
        );
        !self.validity.get(index)
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 坐标缓冲。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 线偏移。
    pub fn line_offsets(&self) -> &[i32] {
        &self.line_offsets
    }

    /// 几何偏移。
    pub fn geom_offsets(&self) -> &[i32] {
        &self.geom_offsets
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 取第 `index` 个多线。
    pub fn multi_line_string(&self, index: usize) -> Option<MultiLineString> {
        assert!(
            index < self.len,
            "多线数组下标越界: {index} >= {}",
            self.len
        );
        if !self.validity.get(index) {
            return None;
        }
        let element = self.offset + index;
        let line_start = self.geom_offsets[element] as usize;
        let line_end = self.geom_offsets[element + 1] as usize;
        let lines = (line_start..line_end)
            .map(|line| extract_line(&self.coords, &self.line_offsets, line))
            .collect();
        Some(MultiLineString::new(lines))
    }

    /// 取第 `index` 个几何。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.multi_line_string(index).map(Geometry::MultiLineString)
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "多线数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            line_offsets: Arc::clone(&self.line_offsets),
            geom_offsets: Arc::clone(&self.geom_offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        check_monotonic(&self.line_offsets, self.coords.len(), "多线数组线偏移")?;
        let line_count = self.line_offsets.len().saturating_sub(1);
        check_monotonic(&self.geom_offsets, line_count, "多线数组几何偏移")?;
        if self.geom_offsets.last().copied().unwrap_or(0) as usize != line_count {
            return Err(DataError::InvalidGeometry(
                "多线数组几何偏移末项应等于线数量".to_string(),
            ));
        }
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len + 1 > self.geom_offsets.len() {
            return Err(DataError::InvalidGeometry(format!(
                "多线数组范围越界: offset={}, len={}, 几何偏移数={}",
                self.offset,
                self.len,
                self.geom_offsets.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size()
            + (self.line_offsets.len() + self.geom_offsets.len()) * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && Arc::ptr_eq(&self.line_offsets, &other.line_offsets)
            && Arc::ptr_eq(&self.geom_offsets, &other.geom_offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                let element = self.offset + index;
                let line_start = self.geom_offsets[element] as usize;
                let line_end = self.geom_offsets[element + 1] as usize;
                for line in line_start..line_end {
                    let start = self.line_offsets[line] as usize;
                    let end = self.line_offsets[line + 1] as usize;
                    include_range(&mut extent, &self.coords, start, end);
                }
            }
        }
        extent
    }
}

/// 多线数组构建器。
#[derive(Debug, Clone)]
pub struct MultiLineStringArrayBuilder {
    coords: CoordBufferBuilder,
    line_offsets: Vec<i32>,
    geom_offsets: Vec<i32>,
    validity: BitmapBuilder,
    len: usize,
    overflow: bool,
}

impl Default for MultiLineStringArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiLineStringArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            line_offsets: vec![0],
            geom_offsets: vec![0],
            validity: BitmapBuilder::new(),
            len: 0,
            overflow: false,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        let lines = self.line_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, lines, &mut self.overflow);
        self.validity.push(false);
        self.len += 1;
    }

    /// 追加多线。
    pub fn push_multi_line(&mut self, multi: &MultiLineString) {
        for line in &multi.lines {
            self.coords.extend_coords(&line.coords);
            let current = self.coords.len();
            push_offset(&mut self.line_offsets, current, &mut self.overflow);
        }
        let lines = self.line_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, lines, &mut self.overflow);
        self.validity.push(true);
        self.len += 1;
    }

    /// 完成构造。
    pub fn finish(self) -> Result<MultiLineStringArray> {
        if self.overflow {
            return Err(DataError::InvalidGeometry(
                "多线数组坐标数量超过 i32 偏移上限".to_string(),
            ));
        }
        let len = self.len;
        Ok(MultiLineStringArray::from_parts(
            self.coords.finish(),
            Arc::from(self.line_offsets),
            Arc::from(self.geom_offsets),
            self.validity.finish(),
            0,
            len,
        ))
    }
}

// ---------------------------------------------------------------------------
// MultiPolygonArray
// ---------------------------------------------------------------------------

/// 多面数组：坐标缓冲 + 环偏移 + 面偏移 + 几何偏移。
#[derive(Debug, Clone)]
pub struct MultiPolygonArray {
    coords: CoordBuffer,
    ring_offsets: Arc<[i32]>,
    poly_offsets: Arc<[i32]>,
    geom_offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl MultiPolygonArray {
    /// 构造并校验。
    pub fn new(
        coords: CoordBuffer,
        ring_offsets: Vec<i32>,
        poly_offsets: Vec<i32>,
        geom_offsets: Vec<i32>,
        validity: Bitmap,
    ) -> Result<Self> {
        validate_finite(&coords)?;
        check_monotonic(&ring_offsets, coords.len(), "多面数组环偏移")?;
        let ring_count = ring_offsets.len().saturating_sub(1);
        check_monotonic(&poly_offsets, ring_count, "多面数组面偏移")?;
        if poly_offsets.last().copied().unwrap_or(0) as usize != ring_count {
            return Err(DataError::InvalidGeometry(
                "多面数组面偏移末项应等于环数量".to_string(),
            ));
        }
        let poly_count = poly_offsets.len().saturating_sub(1);
        check_monotonic(&geom_offsets, poly_count, "多面数组几何偏移")?;
        if geom_offsets.last().copied().unwrap_or(0) as usize != poly_count {
            return Err(DataError::InvalidGeometry(
                "多面数组几何偏移末项应等于面数量".to_string(),
            ));
        }
        let len = geom_offsets.len().saturating_sub(1);
        validate_validity(&validity, len)?;
        Ok(Self {
            coords,
            ring_offsets: Arc::from(ring_offsets),
            poly_offsets: Arc::from(poly_offsets),
            geom_offsets: Arc::from(geom_offsets),
            validity,
            offset: 0,
            len,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        coords: CoordBuffer,
        ring_offsets: Arc<[i32]>,
        poly_offsets: Arc<[i32]>,
        geom_offsets: Arc<[i32]>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            coords,
            ring_offsets,
            poly_offsets,
            geom_offsets,
            validity,
            offset,
            len,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(
            index < self.len,
            "多面数组下标越界: {index} >= {}",
            self.len
        );
        !self.validity.get(index)
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 坐标缓冲。
    pub fn coords(&self) -> &CoordBuffer {
        &self.coords
    }

    /// 环偏移。
    pub fn ring_offsets(&self) -> &[i32] {
        &self.ring_offsets
    }

    /// 面偏移。
    pub fn poly_offsets(&self) -> &[i32] {
        &self.poly_offsets
    }

    /// 几何偏移。
    pub fn geom_offsets(&self) -> &[i32] {
        &self.geom_offsets
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// 取第 `index` 个多面。
    pub fn multi_polygon(&self, index: usize) -> Option<MultiPolygon> {
        assert!(
            index < self.len,
            "多面数组下标越界: {index} >= {}",
            self.len
        );
        if !self.validity.get(index) {
            return None;
        }
        let element = self.offset + index;
        let poly_start = self.geom_offsets[element] as usize;
        let poly_end = self.geom_offsets[element + 1] as usize;
        let polygons = (poly_start..poly_end)
            .map(|poly| extract_polygon(&self.coords, &self.ring_offsets, &self.poly_offsets, poly))
            .collect();
        Some(MultiPolygon::new(polygons))
    }

    /// 取第 `index` 个几何。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        self.multi_polygon(index).map(Geometry::MultiPolygon)
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "多面数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            coords: self.coords.clone(),
            ring_offsets: Arc::clone(&self.ring_offsets),
            poly_offsets: Arc::clone(&self.poly_offsets),
            geom_offsets: Arc::clone(&self.geom_offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        validate_finite(&self.coords)?;
        check_monotonic(&self.ring_offsets, self.coords.len(), "多面数组环偏移")?;
        let ring_count = self.ring_offsets.len().saturating_sub(1);
        check_monotonic(&self.poly_offsets, ring_count, "多面数组面偏移")?;
        if self.poly_offsets.last().copied().unwrap_or(0) as usize != ring_count {
            return Err(DataError::InvalidGeometry(
                "多面数组面偏移末项应等于环数量".to_string(),
            ));
        }
        let poly_count = self.poly_offsets.len().saturating_sub(1);
        check_monotonic(&self.geom_offsets, poly_count, "多面数组几何偏移")?;
        if self.geom_offsets.last().copied().unwrap_or(0) as usize != poly_count {
            return Err(DataError::InvalidGeometry(
                "多面数组几何偏移末项应等于面数量".to_string(),
            ));
        }
        validate_validity(&self.validity, self.len)?;
        if self.offset + self.len + 1 > self.geom_offsets.len() {
            return Err(DataError::InvalidGeometry(format!(
                "多面数组范围越界: offset={}, len={}, 几何偏移数={}",
                self.offset,
                self.len,
                self.geom_offsets.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.coords.memory_size()
            + (self.ring_offsets.len() + self.poly_offsets.len() + self.geom_offsets.len())
                * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.coords.shares_buffers_with(&other.coords)
            && Arc::ptr_eq(&self.ring_offsets, &other.ring_offsets)
            && Arc::ptr_eq(&self.poly_offsets, &other.poly_offsets)
            && Arc::ptr_eq(&self.geom_offsets, &other.geom_offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }

    /// 包围盒。
    pub fn extent(&self) -> Option<Extent> {
        let mut extent = None;
        for index in 0..self.len {
            if self.validity.get(index) {
                let element = self.offset + index;
                let poly_start = self.geom_offsets[element] as usize;
                let poly_end = self.geom_offsets[element + 1] as usize;
                for poly in poly_start..poly_end {
                    let ring_start = self.poly_offsets[poly] as usize;
                    let ring_end = self.poly_offsets[poly + 1] as usize;
                    for ring in ring_start..ring_end {
                        let start = self.ring_offsets[ring] as usize;
                        let end = self.ring_offsets[ring + 1] as usize;
                        include_range(&mut extent, &self.coords, start, end);
                    }
                }
            }
        }
        extent
    }
}

/// 多面数组构建器。
#[derive(Debug, Clone)]
pub struct MultiPolygonArrayBuilder {
    coords: CoordBufferBuilder,
    ring_offsets: Vec<i32>,
    poly_offsets: Vec<i32>,
    geom_offsets: Vec<i32>,
    validity: BitmapBuilder,
    len: usize,
    overflow: bool,
}

impl Default for MultiPolygonArrayBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiPolygonArrayBuilder {
    /// 二维（XY）构建器。
    pub fn new() -> Self {
        Self::with_dim(CoordDim::Xy)
    }

    /// 指定维度构建器。
    pub fn with_dim(dim: CoordDim) -> Self {
        Self {
            coords: CoordBufferBuilder::new(dim),
            ring_offsets: vec![0],
            poly_offsets: vec![0],
            geom_offsets: vec![0],
            validity: BitmapBuilder::new(),
            len: 0,
            overflow: false,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        let polygons = self.poly_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, polygons, &mut self.overflow);
        self.validity.push(false);
        self.len += 1;
    }

    /// 追加多面。
    pub fn push_multi_polygon(&mut self, multi: &MultiPolygon) {
        for polygon in &multi.polygons {
            for ring in polygon.rings() {
                self.coords.extend_coords(&ring.coords);
                let current = self.coords.len();
                push_offset(&mut self.ring_offsets, current, &mut self.overflow);
            }
            let rings = self.ring_offsets.len() - 1;
            push_offset(&mut self.poly_offsets, rings, &mut self.overflow);
        }
        let polygons = self.poly_offsets.len() - 1;
        push_offset(&mut self.geom_offsets, polygons, &mut self.overflow);
        self.validity.push(true);
        self.len += 1;
    }

    /// 完成构造。
    pub fn finish(self) -> Result<MultiPolygonArray> {
        if self.overflow {
            return Err(DataError::InvalidGeometry(
                "多面数组坐标数量超过 i32 偏移上限".to_string(),
            ));
        }
        let len = self.len;
        Ok(MultiPolygonArray::from_parts(
            self.coords.finish(),
            Arc::from(self.ring_offsets),
            Arc::from(self.poly_offsets),
            Arc::from(self.geom_offsets),
            self.validity.finish(),
            0,
            len,
        ))
    }
}

// ---------------------------------------------------------------------------
// GeometryArray
// ---------------------------------------------------------------------------

/// 几何数组（六种 GeoArrow 几何类型统一枚举）。
#[derive(Debug, Clone)]
pub enum GeometryArray {
    /// 点数组。
    Point(PointArray),
    /// 线数组。
    LineString(LineStringArray),
    /// 面数组。
    Polygon(PolygonArray),
    /// 多点数组。
    MultiPoint(MultiPointArray),
    /// 多线数组。
    MultiLineString(MultiLineStringArray),
    /// 多面数组。
    MultiPolygon(MultiPolygonArray),
}

impl GeometryArray {
    /// 由可选几何序列构造（`None` 为空值）。
    pub fn from_optional_geometries(
        geometry_type: GeoArrowType,
        geometries: impl IntoIterator<Item = Option<Geometry>>,
    ) -> Result<Self> {
        let mut builder = GeometryArrayBuilder::new(geometry_type);
        for geometry in geometries {
            match geometry {
                Some(geometry) => builder.push(&geometry)?,
                None => builder.push_null(),
            }
        }
        builder.finish()
    }

    /// 几何类型。
    pub fn geometry_type(&self) -> GeoArrowType {
        match self {
            Self::Point(_) => GeoArrowType::Point,
            Self::LineString(_) => GeoArrowType::LineString,
            Self::Polygon(_) => GeoArrowType::Polygon,
            Self::MultiPoint(_) => GeoArrowType::MultiPoint,
            Self::MultiLineString(_) => GeoArrowType::MultiLineString,
            Self::MultiPolygon(_) => GeoArrowType::MultiPolygon,
        }
    }

    /// 要素数量。
    pub fn len(&self) -> usize {
        match self {
            Self::Point(array) => array.len(),
            Self::LineString(array) => array.len(),
            Self::Polygon(array) => array.len(),
            Self::MultiPoint(array) => array.len(),
            Self::MultiLineString(array) => array.len(),
            Self::MultiPolygon(array) => array.len(),
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 坐标维度。
    pub fn dim(&self) -> CoordDim {
        match self {
            Self::Point(array) => array.coords().dim(),
            Self::LineString(array) => array.coords().dim(),
            Self::Polygon(array) => array.coords().dim(),
            Self::MultiPoint(array) => array.coords().dim(),
            Self::MultiLineString(array) => array.coords().dim(),
            Self::MultiPolygon(array) => array.coords().dim(),
        }
    }

    /// 是否空值（越界 panic）。
    pub fn is_null(&self, index: usize) -> bool {
        match self {
            Self::Point(array) => array.is_null(index),
            Self::LineString(array) => array.is_null(index),
            Self::Polygon(array) => array.is_null(index),
            Self::MultiPoint(array) => array.is_null(index),
            Self::MultiLineString(array) => array.is_null(index),
            Self::MultiPolygon(array) => array.is_null(index),
        }
    }

    /// 当前切片对应的有效性位图（长度 = `len()`）。
    pub fn validity(&self) -> Bitmap {
        match self {
            Self::Point(array) => array.validity().clone(),
            Self::LineString(array) => array.validity().clone(),
            Self::Polygon(array) => array.validity().clone(),
            Self::MultiPoint(array) => array.validity().clone(),
            Self::MultiLineString(array) => array.validity().clone(),
            Self::MultiPolygon(array) => array.validity().clone(),
        }
    }

    /// 取第 `index` 个几何（空值返回 `None`；越界 panic）。
    pub fn get(&self, index: usize) -> Option<Geometry> {
        match self {
            Self::Point(array) => array.get(index),
            Self::LineString(array) => array.get(index),
            Self::Polygon(array) => array.get(index),
            Self::MultiPoint(array) => array.get(index),
            Self::MultiLineString(array) => array.get(index),
            Self::MultiPolygon(array) => array.get(index),
        }
    }

    /// 零拷贝切片（`offset + len <= self.len()`）。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        match self {
            Self::Point(array) => Self::Point(array.slice(offset, len)),
            Self::LineString(array) => Self::LineString(array.slice(offset, len)),
            Self::Polygon(array) => Self::Polygon(array.slice(offset, len)),
            Self::MultiPoint(array) => Self::MultiPoint(array.slice(offset, len)),
            Self::MultiLineString(array) => Self::MultiLineString(array.slice(offset, len)),
            Self::MultiPolygon(array) => Self::MultiPolygon(array.slice(offset, len)),
        }
    }

    /// 包围盒（忽略空值与空几何）。
    pub fn extent(&self) -> Option<Extent> {
        match self {
            Self::Point(array) => array.extent(),
            Self::LineString(array) => array.extent(),
            Self::Polygon(array) => array.extent(),
            Self::MultiPoint(array) => array.extent(),
            Self::MultiLineString(array) => array.extent(),
            Self::MultiPolygon(array) => array.extent(),
        }
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        match self {
            Self::Point(array) => array.memory_size(),
            Self::LineString(array) => array.memory_size(),
            Self::Polygon(array) => array.memory_size(),
            Self::MultiPoint(array) => array.memory_size(),
            Self::MultiLineString(array) => array.memory_size(),
            Self::MultiPolygon(array) => array.memory_size(),
        }
    }

    /// 是否与另一几何数组共享底层缓冲（零拷贝切片后为 `true`）。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Point(a), Self::Point(b)) => a.shares_buffers_with(b),
            (Self::LineString(a), Self::LineString(b)) => a.shares_buffers_with(b),
            (Self::Polygon(a), Self::Polygon(b)) => a.shares_buffers_with(b),
            (Self::MultiPoint(a), Self::MultiPoint(b)) => a.shares_buffers_with(b),
            (Self::MultiLineString(a), Self::MultiLineString(b)) => a.shares_buffers_with(b),
            (Self::MultiPolygon(a), Self::MultiPolygon(b)) => a.shares_buffers_with(b),
            _ => false,
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Point(array) => array.validate(),
            Self::LineString(array) => array.validate(),
            Self::Polygon(array) => array.validate(),
            Self::MultiPoint(array) => array.validate(),
            Self::MultiLineString(array) => array.validate(),
            Self::MultiPolygon(array) => array.validate(),
        }
    }

    /// 拼接两个同类型、同维度的几何数组（生成新缓冲）。
    pub fn concat(&self, other: &Self) -> Result<Self> {
        let geometry_type = self.geometry_type();
        if geometry_type != other.geometry_type() {
            return Err(DataError::InvalidGeometry(format!(
                "几何数组类型不一致: {} vs {}",
                geometry_type.extension_name(),
                other.geometry_type().extension_name()
            )));
        }
        if self.dim() != other.dim() {
            return Err(DataError::InvalidGeometry(format!(
                "几何数组维度不一致: {} vs {}",
                self.dim().name(),
                other.dim().name()
            )));
        }
        let mut builder = GeometryArrayBuilder::new_with_dim(geometry_type, self.dim());
        for index in 0..self.len() {
            match self.get(index) {
                Some(geometry) => builder.push(&geometry)?,
                None => builder.push_null(),
            }
        }
        for index in 0..other.len() {
            match other.get(index) {
                Some(geometry) => builder.push(&geometry)?,
                None => builder.push_null(),
            }
        }
        builder.finish()
    }
}

#[derive(Serialize, Deserialize)]
struct GeometryArrayRepr {
    geometry_type: GeoArrowType,
    coords: CoordBuffer,
    validity: Bitmap,
    offset: usize,
    len: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    offsets: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    line_offsets: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ring_offsets: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    poly_offsets: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    geom_offsets: Vec<i32>,
}

impl Serialize for GeometryArray {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut repr = GeometryArrayRepr {
            geometry_type: self.geometry_type(),
            coords: CoordBuffer::from_coords(&[]),
            validity: Bitmap::empty(),
            offset: 0,
            len: self.len(),
            offsets: Vec::new(),
            line_offsets: Vec::new(),
            ring_offsets: Vec::new(),
            poly_offsets: Vec::new(),
            geom_offsets: Vec::new(),
        };
        match self {
            Self::Point(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
            }
            Self::LineString(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
                repr.offsets = array.offsets().to_vec();
            }
            Self::Polygon(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
                repr.ring_offsets = array.ring_offsets().to_vec();
                repr.geom_offsets = array.geom_offsets().to_vec();
            }
            Self::MultiPoint(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
                repr.geom_offsets = array.geom_offsets().to_vec();
            }
            Self::MultiLineString(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
                repr.line_offsets = array.line_offsets().to_vec();
                repr.geom_offsets = array.geom_offsets().to_vec();
            }
            Self::MultiPolygon(array) => {
                repr.coords = array.coords().clone();
                repr.validity = array.validity().clone();
                repr.offset = array.offset();
                repr.ring_offsets = array.ring_offsets().to_vec();
                repr.poly_offsets = array.poly_offsets().to_vec();
                repr.geom_offsets = array.geom_offsets().to_vec();
            }
        }
        repr.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for GeometryArray {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let repr = GeometryArrayRepr::deserialize(deserializer)?;
        let array = match repr.geometry_type {
            GeoArrowType::Point => {
                let array = PointArray {
                    coords: repr.coords,
                    validity: repr.validity,
                    offset: repr.offset,
                    len: repr.len,
                };
                GeometryArray::Point(array)
            }
            GeoArrowType::LineString => GeometryArray::LineString(LineStringArray::from_parts(
                repr.coords,
                Arc::from(repr.offsets),
                repr.validity,
                repr.offset,
                repr.len,
            )),
            GeoArrowType::Polygon => GeometryArray::Polygon(PolygonArray::from_parts(
                repr.coords,
                Arc::from(repr.ring_offsets),
                Arc::from(repr.geom_offsets),
                repr.validity,
                repr.offset,
                repr.len,
            )),
            GeoArrowType::MultiPoint => GeometryArray::MultiPoint(MultiPointArray::from_parts(
                repr.coords,
                Arc::from(repr.geom_offsets),
                repr.validity,
                repr.offset,
                repr.len,
            )),
            GeoArrowType::MultiLineString => {
                GeometryArray::MultiLineString(MultiLineStringArray::from_parts(
                    repr.coords,
                    Arc::from(repr.line_offsets),
                    Arc::from(repr.geom_offsets),
                    repr.validity,
                    repr.offset,
                    repr.len,
                ))
            }
            GeoArrowType::MultiPolygon => {
                GeometryArray::MultiPolygon(MultiPolygonArray::from_parts(
                    repr.coords,
                    Arc::from(repr.ring_offsets),
                    Arc::from(repr.poly_offsets),
                    Arc::from(repr.geom_offsets),
                    repr.validity,
                    repr.offset,
                    repr.len,
                ))
            }
        };
        array.validate().map_err(D::Error::custom)?;
        Ok(array)
    }
}

// ---------------------------------------------------------------------------
// GeometryArrayBuilder
// ---------------------------------------------------------------------------

/// 几何数组统一构建器（按几何类型分派到专用构建器）。
#[derive(Debug, Clone)]
pub struct GeometryArrayBuilder {
    inner: GeometryArrayBuilderInner,
}

#[derive(Debug, Clone)]
enum GeometryArrayBuilderInner {
    Point(PointArrayBuilder),
    LineString(LineStringArrayBuilder),
    Polygon(PolygonArrayBuilder),
    MultiPoint(MultiPointArrayBuilder),
    MultiLineString(MultiLineStringArrayBuilder),
    MultiPolygon(MultiPolygonArrayBuilder),
}

impl GeometryArrayBuilder {
    /// 按几何类型创建二维（XY）构建器。
    pub fn new(geometry_type: GeoArrowType) -> Self {
        Self::new_with_dim(geometry_type, CoordDim::Xy)
    }

    /// 按几何类型与坐标维度创建构建器。
    pub fn new_with_dim(geometry_type: GeoArrowType, dim: CoordDim) -> Self {
        let inner = match geometry_type {
            GeoArrowType::Point => {
                GeometryArrayBuilderInner::Point(PointArrayBuilder::with_dim(dim))
            }
            GeoArrowType::LineString => {
                GeometryArrayBuilderInner::LineString(LineStringArrayBuilder::with_dim(dim))
            }
            GeoArrowType::Polygon => {
                GeometryArrayBuilderInner::Polygon(PolygonArrayBuilder::with_dim(dim))
            }
            GeoArrowType::MultiPoint => {
                GeometryArrayBuilderInner::MultiPoint(MultiPointArrayBuilder::with_dim(dim))
            }
            GeoArrowType::MultiLineString => GeometryArrayBuilderInner::MultiLineString(
                MultiLineStringArrayBuilder::with_dim(dim),
            ),
            GeoArrowType::MultiPolygon => {
                GeometryArrayBuilderInner::MultiPolygon(MultiPolygonArrayBuilder::with_dim(dim))
            }
        };
        Self { inner }
    }

    /// 目标几何类型。
    pub fn geometry_type(&self) -> GeoArrowType {
        match &self.inner {
            GeometryArrayBuilderInner::Point(_) => GeoArrowType::Point,
            GeometryArrayBuilderInner::LineString(_) => GeoArrowType::LineString,
            GeometryArrayBuilderInner::Polygon(_) => GeoArrowType::Polygon,
            GeometryArrayBuilderInner::MultiPoint(_) => GeoArrowType::MultiPoint,
            GeometryArrayBuilderInner::MultiLineString(_) => GeoArrowType::MultiLineString,
            GeometryArrayBuilderInner::MultiPolygon(_) => GeoArrowType::MultiPolygon,
        }
    }

    /// 已追加元素数量。
    pub fn len(&self) -> usize {
        match &self.inner {
            GeometryArrayBuilderInner::Point(builder) => builder.len(),
            GeometryArrayBuilderInner::LineString(builder) => builder.len(),
            GeometryArrayBuilderInner::Polygon(builder) => builder.len(),
            GeometryArrayBuilderInner::MultiPoint(builder) => builder.len(),
            GeometryArrayBuilderInner::MultiLineString(builder) => builder.len(),
            GeometryArrayBuilderInner::MultiPolygon(builder) => builder.len(),
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 追加一个几何（校验类型匹配与坐标有限）。
    pub fn push(&mut self, geometry: &Geometry) -> Result<()> {
        let expected = self.geometry_type();
        let actual = geometry_type_of(geometry);
        if expected != actual {
            return Err(DataError::InvalidGeometry(format!(
                "几何类型不匹配: 期望 {}，实际 {}",
                expected.extension_name(),
                actual.extension_name()
            )));
        }
        geometry.validate()?;
        match (&mut self.inner, geometry) {
            (GeometryArrayBuilderInner::Point(builder), Geometry::Point(point)) => {
                builder.push_point(point);
                Ok(())
            }
            (GeometryArrayBuilderInner::LineString(builder), Geometry::LineString(line)) => {
                builder.push_line(line);
                Ok(())
            }
            (GeometryArrayBuilderInner::Polygon(builder), Geometry::Polygon(polygon)) => {
                builder.push_polygon(polygon);
                Ok(())
            }
            (GeometryArrayBuilderInner::MultiPoint(builder), Geometry::MultiPoint(multi)) => {
                builder.push_multi_point(multi);
                Ok(())
            }
            (
                GeometryArrayBuilderInner::MultiLineString(builder),
                Geometry::MultiLineString(multi),
            ) => {
                builder.push_multi_line(multi);
                Ok(())
            }
            (GeometryArrayBuilderInner::MultiPolygon(builder), Geometry::MultiPolygon(multi)) => {
                builder.push_multi_polygon(multi);
                Ok(())
            }
            _ => Err(DataError::InvalidGeometry(format!(
                "几何类型不匹配: 期望 {}，实际 {}",
                expected.extension_name(),
                actual.extension_name()
            ))),
        }
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        match &mut self.inner {
            GeometryArrayBuilderInner::Point(builder) => builder.push_null(),
            GeometryArrayBuilderInner::LineString(builder) => builder.push_null(),
            GeometryArrayBuilderInner::Polygon(builder) => builder.push_null(),
            GeometryArrayBuilderInner::MultiPoint(builder) => builder.push_null(),
            GeometryArrayBuilderInner::MultiLineString(builder) => builder.push_null(),
            GeometryArrayBuilderInner::MultiPolygon(builder) => builder.push_null(),
        }
    }

    /// 完成构造。
    pub fn finish(self) -> Result<GeometryArray> {
        match self.inner {
            GeometryArrayBuilderInner::Point(builder) => Ok(GeometryArray::Point(builder.finish())),
            GeometryArrayBuilderInner::LineString(builder) => {
                Ok(GeometryArray::LineString(builder.finish()?))
            }
            GeometryArrayBuilderInner::Polygon(builder) => {
                Ok(GeometryArray::Polygon(builder.finish()?))
            }
            GeometryArrayBuilderInner::MultiPoint(builder) => {
                Ok(GeometryArray::MultiPoint(builder.finish()?))
            }
            GeometryArrayBuilderInner::MultiLineString(builder) => {
                Ok(GeometryArray::MultiLineString(builder.finish()?))
            }
            GeometryArrayBuilderInner::MultiPolygon(builder) => {
                Ok(GeometryArray::MultiPolygon(builder.finish()?))
            }
        }
    }
}
