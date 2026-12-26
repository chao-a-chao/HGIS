//! 选择模型（T1041）：按属性、按图形、按位置（空间索引）与选择模式（新建/添加/移除/交集）。
//!
//! 设计口径见 `docs/34-选择模型口径.md`：
//! - 选择结果统一用规范化 [`SelectionSet`]（升序去重）表示，元素为要素行下标（0 基，与
//!   `FeatureCollection` / `Session::Selection` 的要素 ID 一致）；
//! - [`SelectionMode`] 定义四种模式：新建（替换）/ 添加（并集）/ 移除（差集）/ 交集；
//! - 按属性复用数据层 [`Predicate`]（SQL 空值语义），按图形/按位置在 [`SelectionIndex`]
//!   （静态 R-tree）候选集上做精确几何判定；百万要素按位置选择只做索引检索 + 精确判定，< 1s；
//! - 按位置选择以源集合中「当前选中要素」的几何为查询图形，目标要素与其相交即命中；
//! - [`Session::apply_selection`] 把选择结果按模式写回会话（产生 `SelectionChanged` 事件，可撤销）。

use hgis_core::{HgisError, Result};
use hgis_data::{FeatureCollection, Predicate, RTree};
use hgis_geom::{Coord, Extent, Geometry, LineString, Polygon};
use serde::{Deserialize, Serialize};

use crate::session::{LayerId, Session};

/// 几何判等/共线容差（平面坐标）。
const EPS: f64 = 1e-12;

/// 选择模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    /// 新建：用本次命中结果替换当前选择。
    New,
    /// 添加：本次命中与当前选择求并集。
    Add,
    /// 移除：从当前选择中减去本次命中。
    Remove,
    /// 交集：保留当前选择与本次命中的公共部分。
    Intersect,
}

impl SelectionMode {
    /// 稳定短名（用于日志/参数）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Intersect => "intersect",
        }
    }
}

/// 规范化选择集：要素 ID 升序去重。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<u64>", into = "Vec<u64>")]
pub struct SelectionSet {
    ids: Vec<u64>,
}

impl SelectionSet {
    /// 由任意要素 ID 序列构造（自动升序去重）。
    pub fn new(ids: impl IntoIterator<Item = u64>) -> Self {
        let mut ids: Vec<u64> = ids.into_iter().collect();
        ids.sort_unstable();
        ids.dedup();
        Self { ids }
    }

    /// 规范化后的要素 ID 切片（升序）。
    pub fn ids(&self) -> &[u64] {
        &self.ids
    }

    /// 选中要素数量。
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// 是否包含指定要素。
    pub fn contains(&self, id: u64) -> bool {
        self.ids.binary_search(&id).is_ok()
    }

    /// 按选择模式把 `incoming` 合并到当前选择，返回新的规范化选择集。
    pub fn combine(&self, incoming: impl IntoIterator<Item = u64>, mode: SelectionMode) -> Self {
        let incoming = Self::new(incoming);
        match mode {
            SelectionMode::New => incoming,
            SelectionMode::Add => {
                let mut ids = self.ids.clone();
                ids.extend_from_slice(&incoming.ids);
                Self::new(ids)
            }
            SelectionMode::Remove => Self {
                ids: self
                    .ids
                    .iter()
                    .copied()
                    .filter(|id| !incoming.contains(*id))
                    .collect(),
            },
            SelectionMode::Intersect => Self {
                ids: self
                    .ids
                    .iter()
                    .copied()
                    .filter(|id| incoming.contains(*id))
                    .collect(),
            },
        }
    }
}

impl From<Vec<u64>> for SelectionSet {
    fn from(ids: Vec<u64>) -> Self {
        Self::new(ids)
    }
}

impl From<SelectionSet> for Vec<u64> {
    fn from(set: SelectionSet) -> Self {
        set.ids
    }
}

impl FromIterator<u64> for SelectionSet {
    fn from_iter<I: IntoIterator<Item = u64>>(iter: I) -> Self {
        Self::new(iter)
    }
}

/// 图形选择形状（地图坐标，精确几何判定）。
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionShape {
    /// 点选（`tolerance` 为地图单位容差，≥ 0，0 表示严格命中）。
    Point {
        /// 点击位置。
        point: Coord,
        /// 容差（地图单位）。
        tolerance: f64,
    },
    /// 矩形框选（含边界；与几何真实相交，而非仅包围盒相交）。
    Extent(Extent),
    /// 多边形套索（支持内环孔洞）。
    Polygon(Polygon),
}

impl SelectionShape {
    /// 无容差点选。
    pub fn point(point: Coord) -> Self {
        Self::Point {
            point,
            tolerance: 0.0,
        }
    }

    /// 带容差点选（需有限且 ≥ 0）。
    pub fn point_with_tolerance(point: Coord, tolerance: f64) -> Self {
        Self::Point { point, tolerance }
    }

    /// 矩形框选。
    pub fn extent(extent: Extent) -> Self {
        Self::Extent(extent)
    }

    /// 多边形套索。
    pub fn polygon(polygon: Polygon) -> Self {
        Self::Polygon(polygon)
    }

    /// 校验形状合法性：坐标有限、容差 ≥ 0、范围上下限有序、多边形非空且环至少 3 个顶点。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Point { point, tolerance } => {
                if !point.is_finite() {
                    return Err(HgisError::InvalidInput(format!(
                        "点选坐标必须为有限数: ({}, {})",
                        point.x, point.y
                    )));
                }
                if !tolerance.is_finite() || *tolerance < 0.0 {
                    return Err(HgisError::InvalidInput(format!(
                        "点选容差必须为有限非负数，实际 {tolerance}"
                    )));
                }
                Ok(())
            }
            Self::Extent(extent) => {
                Extent::new(extent.min_x, extent.min_y, extent.max_x, extent.max_y)
                    .map_err(|error| HgisError::InvalidInput(format!("选择范围无效: {error}")))?;
                Ok(())
            }
            Self::Polygon(polygon) => validate_polygon(polygon, "选择多边形"),
        }
    }

    /// 查询外包框（用于空间索引候选检索）；形状非法时返回 `None`。
    pub fn extent_of(&self) -> Option<Extent> {
        match self {
            Self::Point { point, tolerance } => {
                if !point.is_finite() || !tolerance.is_finite() || *tolerance < 0.0 {
                    return None;
                }
                Extent::new(
                    point.x - tolerance,
                    point.y - tolerance,
                    point.x + tolerance,
                    point.y + tolerance,
                )
                .ok()
            }
            Self::Extent(extent) => {
                Extent::new(extent.min_x, extent.min_y, extent.max_x, extent.max_y).ok()
            }
            Self::Polygon(polygon) => {
                validate_polygon(polygon, "选择多边形").ok()?;
                polygon.bbox()
            }
        }
    }

    fn matches(&self, geometry: &Geometry) -> bool {
        match self {
            Self::Point { point, tolerance } => {
                distance_point_to_geometry(*point, geometry) <= *tolerance + EPS
            }
            Self::Extent(extent) => geometry_intersects_extent(geometry, extent),
            Self::Polygon(polygon) => geometry_intersects_polygon(geometry, polygon),
        }
    }
}

fn validate_polygon(polygon: &Polygon, label: &str) -> Result<()> {
    if polygon.exterior.is_empty() {
        return Err(HgisError::InvalidInput(format!("{label}不能为空")));
    }
    for ring in polygon.rings() {
        if ring.coords.len() < 3 {
            return Err(HgisError::InvalidInput(format!(
                "{label}环至少需要 3 个顶点，实际 {}",
                ring.coords.len()
            )));
        }
        if !ring.coords.iter().all(|coord| coord.is_finite()) {
            return Err(HgisError::InvalidInput(format!("{label}包含非有限坐标")));
        }
    }
    Ok(())
}

/// 静态空间索引：构建一次供多次选择复用（行下标 ↔ R-tree 条目）。
#[derive(Debug, Clone)]
pub struct SelectionIndex {
    row_count: usize,
    tree: RTree,
}

impl SelectionIndex {
    /// 由要素集合构建（跳过空值/空几何，行下标作为要素 ID）。
    pub fn build(collection: &FeatureCollection) -> Self {
        Self {
            row_count: collection.len(),
            tree: RTree::from_geometries(collection),
        }
    }

    /// 构建索引时集合的行数（用于校验索引与集合匹配）。
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// 已索引的条目数量（不含空几何）。
    pub fn indexed_count(&self) -> usize {
        self.tree.len()
    }

    /// 外包框查询：返回与 `extent` 相交（含边界）的要素 ID，升序去重。
    pub fn query_extent(&self, extent: &Extent) -> Vec<u64> {
        self.tree.query(extent).into_iter().map(u64::from).collect()
    }

    /// 对指定集合执行图形/位置选择（索引须由同一集合构建）。
    pub fn select(
        &self,
        collection: &FeatureCollection,
        shape: &SelectionShape,
        current: &SelectionSet,
        mode: SelectionMode,
    ) -> Result<SelectionSet> {
        select_by_position(collection, self, shape, current, mode)
    }
}

/// 按属性选择：用数据层谓词（SQL 空值语义）筛选要素，按模式合并到 `current`。
pub fn select_by_attributes(
    collection: &FeatureCollection,
    predicate: &Predicate,
    current: &SelectionSet,
    mode: SelectionMode,
) -> Result<SelectionSet> {
    predicate
        .validate(collection.schema())
        .map_err(|error| HgisError::InvalidInput(format!("属性谓词无效: {error}")))?;
    let incoming = collection
        .rows()
        .filter(|row| predicate.matches(row))
        .map(|row| row.index() as u64);
    Ok(current.combine(incoming, mode))
}

/// 按位置选择（空间索引）：以图形形状检索候选并做精确几何判定，按模式合并到 `current`。
pub fn select_by_position(
    collection: &FeatureCollection,
    index: &SelectionIndex,
    shape: &SelectionShape,
    current: &SelectionSet,
    mode: SelectionMode,
) -> Result<SelectionSet> {
    shape.validate()?;
    check_index(collection, index)?;
    let query_extent = shape
        .extent_of()
        .ok_or_else(|| HgisError::InvalidInput("无法计算选择形状外包框".to_string()))?;
    let incoming = index.query_extent(&query_extent).into_iter().filter(|id| {
        let row = usize::try_from(*id).unwrap_or(usize::MAX);
        collection
            .geometry()
            .get(row)
            .is_some_and(|geometry| !geometry.is_empty() && shape.matches(&geometry))
    });
    Ok(current.combine(incoming, mode))
}

/// 按图形选择（便捷入口）：为单次选择临时构建空间索引；重复交互请复用 [`SelectionIndex`]。
pub fn select_by_geometry(
    collection: &FeatureCollection,
    shape: &SelectionShape,
    current: &SelectionSet,
    mode: SelectionMode,
) -> Result<SelectionSet> {
    shape.validate()?;
    let index = SelectionIndex::build(collection);
    select_by_position(collection, &index, shape, current, mode)
}

/// 按位置选择（源图层）：目标集合中与源集合 `source_ids` 选中要素几何相交的要素，按模式合并。
pub fn select_by_location(
    target: &FeatureCollection,
    target_index: &SelectionIndex,
    source: &FeatureCollection,
    source_ids: &SelectionSet,
    current: &SelectionSet,
    mode: SelectionMode,
) -> Result<SelectionSet> {
    check_index(target, target_index)?;
    let mut source_geometries = Vec::with_capacity(source_ids.len());
    let mut query_extent: Option<Extent> = None;
    for &id in source_ids.ids() {
        let row = usize::try_from(id)
            .map_err(|_| HgisError::InvalidInput(format!("源要素 ID 超出范围: {id}")))?;
        if row >= source.len() {
            return Err(HgisError::InvalidInput(format!(
                "源要素 ID 越界: {id} >= {}",
                source.len()
            )));
        }
        let Some(geometry) = source.geometry().get(row) else {
            continue;
        };
        if geometry.is_empty() {
            continue;
        }
        let Some(bbox) = geometry.bbox() else {
            continue;
        };
        query_extent = Some(match query_extent {
            Some(current) => current.union(&bbox),
            None => bbox,
        });
        source_geometries.push(geometry);
    }
    let Some(query_extent) = query_extent else {
        return Ok(current.combine(std::iter::empty(), mode));
    };
    let incoming = target_index
        .query_extent(&query_extent)
        .into_iter()
        .filter(|id| {
            let row = usize::try_from(*id).unwrap_or(usize::MAX);
            target.geometry().get(row).is_some_and(|geometry| {
                !geometry.is_empty()
                    && source_geometries
                        .iter()
                        .any(|source| geometry_intersects(&geometry, source))
            })
        });
    Ok(current.combine(incoming, mode))
}

fn check_index(collection: &FeatureCollection, index: &SelectionIndex) -> Result<()> {
    if index.row_count != collection.len() {
        return Err(HgisError::InvalidInput(format!(
            "空间索引行数 {} 与集合行数 {} 不一致",
            index.row_count,
            collection.len()
        )));
    }
    Ok(())
}

impl Session {
    /// 将当前选择导出为工程快照中 selection 节点的 JSON 数据，包含活动图层与各层行号。
    pub fn selection_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self.selection())
            .map_err(|err| HgisError::Internal(format!("序列化选择集失败：{err}")))
    }

    /// 从工程选择数据段恢复选择。图层应已加载，沿用会话校验与事件机制，失败不改变选择。
    pub fn restore_selection_json(&mut self, bytes: &[u8]) -> Result<()> {
        let selection: crate::session::Selection = serde_json::from_slice(bytes)
            .map_err(|err| HgisError::InvalidInput(format!("选择集数据无效：{err}")))?;
        self.set_selection(selection.active_layer, selection.selected)
    }

    /// 从指定图层的原始集合按升序行号导出选中要素，保留属性、几何、FID 与 CRS。
    /// 行号失效时整体报错，避免静默导出不完整的数据。
    pub fn export_selection(
        &self,
        layer_id: LayerId,
        source: &FeatureCollection,
    ) -> Result<FeatureCollection> {
        if self.layer(layer_id).is_none() {
            return Err(HgisError::InvalidInput(format!("图层 {layer_id} 不存在")));
        }
        let rows: Vec<_> = self
            .selection()
            .selected
            .get(&layer_id)
            .into_iter()
            .flatten()
            .map(|&id| usize::try_from(id).unwrap_or(usize::MAX))
            .collect();
        source.take(&rows).map_err(|err| {
            HgisError::InvalidInput(format!("导出图层 {layer_id} 选择集失败：{err}"))
        })
    }

    /// 按选择模式更新指定图层的选择并写回会话（其他图层选择保留，活动图层设为该图层）。
    ///
    /// 产生 `SelectionChanged` 事件（可撤销）；图层不存在时返回错误且不改变状态。
    pub fn apply_selection(
        &mut self,
        layer_id: LayerId,
        incoming: &SelectionSet,
        mode: SelectionMode,
    ) -> Result<usize> {
        if self.layer(layer_id).is_none() {
            return Err(HgisError::InvalidInput(format!("图层 {layer_id} 不存在")));
        }
        let current = SelectionSet::new(
            self.selection()
                .selected
                .get(&layer_id)
                .cloned()
                .unwrap_or_default(),
        );
        let updated = current.combine(incoming.ids().iter().copied(), mode);
        let mut selected = self.selection().selected.clone();
        if updated.is_empty() {
            selected.remove(&layer_id);
        } else {
            selected.insert(layer_id, updated.ids().to_vec());
        }
        let count = updated.len();
        self.set_selection(Some(layer_id), selected)?;
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// 平面几何相交/距离判定（仅使用 hgis-geom 公开类型）
// ---------------------------------------------------------------------------

fn distance_point_to_geometry(point: Coord, geometry: &Geometry) -> f64 {
    match geometry {
        Geometry::Point(p) => point.distance(p.coord),
        Geometry::LineString(line) => distance_point_to_line(point, line),
        Geometry::Polygon(polygon) => distance_point_to_polygon(point, polygon),
        Geometry::MultiPoint(multi) => multi
            .points
            .iter()
            .map(|p| point.distance(p.coord))
            .fold(f64::INFINITY, f64::min),
        Geometry::MultiLineString(multi) => multi
            .lines
            .iter()
            .map(|line| distance_point_to_line(point, line))
            .fold(f64::INFINITY, f64::min),
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .map(|polygon| distance_point_to_polygon(point, polygon))
            .fold(f64::INFINITY, f64::min),
    }
}

fn distance_point_to_line(point: Coord, line: &LineString) -> f64 {
    let coords = &line.coords;
    if coords.is_empty() {
        return f64::INFINITY;
    }
    if coords.len() == 1 {
        return point.distance(coords[0]);
    }
    line_segments(coords)
        .map(|(a, b)| distance_point_to_segment(point, a, b))
        .fold(f64::INFINITY, f64::min)
}

fn distance_point_to_polygon(point: Coord, polygon: &Polygon) -> f64 {
    if point_in_polygon_location(point, polygon) != Location::Outside {
        return 0.0;
    }
    polygon
        .rings()
        .filter(|ring| !ring.is_empty())
        .map(|ring| distance_point_to_line(point, ring))
        .fold(f64::INFINITY, f64::min)
}

fn distance_point_to_segment(point: Coord, a: Coord, b: Coord) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= EPS * EPS {
        return point.distance(a);
    }
    let t = (((point.x - a.x) * dx + (point.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    point.distance(Coord::new(a.x + t * dx, a.y + t * dy))
}

/// 遍历折线的所有线段（首尾未闭合时不自动补边；环由闭合重复顶点表达）。
fn line_segments(coords: &[Coord]) -> impl Iterator<Item = (Coord, Coord)> + '_ {
    coords.windows(2).map(|pair| (pair[0], pair[1]))
}

fn ring_segments(ring: &LineString) -> impl Iterator<Item = (Coord, Coord)> + '_ {
    ring.coords
        .iter()
        .zip(ring.coords.iter().cycle().skip(1))
        .take(ring.coords.len())
        .map(|(a, b)| (*a, *b))
}

fn point_on_segment(point: Coord, a: Coord, b: Coord) -> bool {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let cross = (point.x - a.x) * dy - (point.y - a.y) * dx;
    let scale = (dx.abs() + dy.abs()).max(1.0);
    if cross.abs() > EPS * scale {
        return false;
    }
    point.x >= a.x.min(b.x) - EPS
        && point.x <= a.x.max(b.x) + EPS
        && point.y >= a.y.min(b.y) - EPS
        && point.y <= a.y.max(b.y) + EPS
}

fn point_on_line(point: Coord, line: &LineString) -> bool {
    let coords = &line.coords;
    match coords.len() {
        0 => false,
        1 => point.distance(coords[0]) <= EPS,
        _ => line_segments(coords).any(|(a, b)| point_on_segment(point, a, b)),
    }
}

fn orient_value(a: Coord, b: Coord, c: Coord) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn orient_sign(value: f64) -> i32 {
    if value > EPS {
        1
    } else if value < -EPS {
        -1
    } else {
        0
    }
}

fn segments_intersect(a: Coord, b: Coord, c: Coord, d: Coord) -> bool {
    let o1 = orient_sign(orient_value(a, b, c));
    let o2 = orient_sign(orient_value(a, b, d));
    let o3 = orient_sign(orient_value(c, d, a));
    let o4 = orient_sign(orient_value(c, d, b));
    if o1 != o2 && o3 != o4 {
        return true;
    }
    (o1 == 0 && point_on_segment(c, a, b))
        || (o2 == 0 && point_on_segment(d, a, b))
        || (o3 == 0 && point_on_segment(a, c, d))
        || (o4 == 0 && point_on_segment(b, c, d))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Location {
    Outside,
    Boundary,
    Inside,
}

fn point_in_ring_location(point: Coord, ring: &LineString) -> Location {
    let coords = &ring.coords;
    if coords.is_empty() {
        return Location::Outside;
    }
    if coords.len() == 1 {
        return if point.distance(coords[0]) <= EPS {
            Location::Boundary
        } else {
            Location::Outside
        };
    }
    for (a, b) in ring_segments(ring) {
        if point_on_segment(point, a, b) {
            return Location::Boundary;
        }
    }
    let mut inside = false;
    for (a, b) in ring_segments(ring) {
        if (a.y > point.y) != (b.y > point.y) {
            let x = a.x + (point.y - a.y) * (b.x - a.x) / (b.y - a.y);
            if x > point.x {
                inside = !inside;
            }
        }
    }
    if inside {
        Location::Inside
    } else {
        Location::Outside
    }
}

fn point_in_polygon_location(point: Coord, polygon: &Polygon) -> Location {
    let outer = point_in_ring_location(point, &polygon.exterior);
    if outer != Location::Inside {
        return outer;
    }
    for hole in &polygon.interiors {
        match point_in_ring_location(point, hole) {
            Location::Inside => return Location::Outside,
            Location::Boundary => return Location::Boundary,
            Location::Outside => {}
        }
    }
    Location::Inside
}

fn geometry_intersects_point(geometry: &Geometry, point: Coord) -> bool {
    match geometry {
        Geometry::Point(p) => point.distance(p.coord) <= EPS,
        Geometry::LineString(line) => point_on_line(point, line),
        Geometry::Polygon(polygon) => {
            point_in_polygon_location(point, polygon) != Location::Outside
        }
        Geometry::MultiPoint(multi) => multi.points.iter().any(|p| point.distance(p.coord) <= EPS),
        Geometry::MultiLineString(multi) => {
            multi.lines.iter().any(|line| point_on_line(point, line))
        }
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .any(|polygon| point_in_polygon_location(point, polygon) != Location::Outside),
    }
}

fn lines_intersect(left: &LineString, right: &LineString) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left.coords.len() == 1 {
        return point_on_line(left.coords[0], right);
    }
    if right.coords.len() == 1 {
        return point_on_line(right.coords[0], left);
    }
    line_segments(&left.coords)
        .any(|(a, b)| line_segments(&right.coords).any(|(c, d)| segments_intersect(a, b, c, d)))
}

fn line_intersects_polygon(line: &LineString, polygon: &Polygon) -> bool {
    if line.is_empty() || polygon.is_empty() {
        return false;
    }
    if line
        .coords
        .iter()
        .any(|&coord| point_in_polygon_location(coord, polygon) != Location::Outside)
    {
        return true;
    }
    let rings: Vec<&LineString> = polygon.rings().collect();
    line_segments(&line.coords).any(|(a, b)| {
        rings
            .iter()
            .any(|ring| ring_segments(ring).any(|(c, d)| segments_intersect(a, b, c, d)))
    })
}

fn polygon_ring_segments_intersect(left: &Polygon, right: &Polygon) -> bool {
    let left_rings: Vec<&LineString> = left.rings().collect();
    let right_rings: Vec<&LineString> = right.rings().collect();
    left_rings.iter().any(|left_ring| {
        ring_segments(left_ring).any(|(a, b)| {
            right_rings.iter().any(|right_ring| {
                ring_segments(right_ring).any(|(c, d)| segments_intersect(a, b, c, d))
            })
        })
    })
}

fn polygons_intersect(left: &Polygon, right: &Polygon) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left
        .exterior
        .coords
        .iter()
        .any(|&coord| point_in_polygon_location(coord, right) != Location::Outside)
    {
        return true;
    }
    if right
        .exterior
        .coords
        .iter()
        .any(|&coord| point_in_polygon_location(coord, left) != Location::Outside)
    {
        return true;
    }
    polygon_ring_segments_intersect(left, right)
}

fn geometry_intersects_polygon(geometry: &Geometry, polygon: &Polygon) -> bool {
    if polygon.is_empty() {
        return false;
    }
    match geometry {
        Geometry::Point(p) => point_in_polygon_location(p.coord, polygon) != Location::Outside,
        Geometry::LineString(line) => line_intersects_polygon(line, polygon),
        Geometry::Polygon(other) => polygons_intersect(other, polygon),
        Geometry::MultiPoint(multi) => multi
            .points
            .iter()
            .any(|p| point_in_polygon_location(p.coord, polygon) != Location::Outside),
        Geometry::MultiLineString(multi) => multi
            .lines
            .iter()
            .any(|line| line_intersects_polygon(line, polygon)),
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .any(|other| polygons_intersect(other, polygon)),
    }
}

fn polygon_intersects_extent(polygon: &Polygon, extent: &Extent) -> bool {
    if polygon.is_empty() {
        return false;
    }
    if polygon
        .exterior
        .coords
        .iter()
        .any(|&coord| extent.contains(coord))
    {
        return true;
    }
    let corners = [
        Coord::new(extent.min_x, extent.min_y),
        Coord::new(extent.max_x, extent.min_y),
        Coord::new(extent.max_x, extent.max_y),
        Coord::new(extent.min_x, extent.max_y),
    ];
    if corners
        .iter()
        .any(|&corner| point_in_polygon_location(corner, polygon) != Location::Outside)
    {
        return true;
    }
    polygon_ring_segments_intersect(polygon, &rect_polygon(extent))
}

fn line_intersects_extent(line: &LineString, extent: &Extent) -> bool {
    if line.is_empty() {
        return false;
    }
    if line.coords.iter().any(|&coord| extent.contains(coord)) {
        return true;
    }
    if line.coords.len() == 1 {
        return false;
    }
    let rect = rect_polygon(extent);
    line_segments(&line.coords)
        .any(|(a, b)| ring_segments(&rect.exterior).any(|(c, d)| segments_intersect(a, b, c, d)))
}

fn rect_polygon(extent: &Extent) -> Polygon {
    Polygon::new(LineString::from_xy(&[
        (extent.min_x, extent.min_y),
        (extent.max_x, extent.min_y),
        (extent.max_x, extent.max_y),
        (extent.min_x, extent.max_y),
        (extent.min_x, extent.min_y),
    ]))
}

fn geometry_intersects_extent(geometry: &Geometry, extent: &Extent) -> bool {
    match geometry {
        Geometry::Point(p) => extent.contains(p.coord),
        Geometry::LineString(line) => line_intersects_extent(line, extent),
        Geometry::Polygon(polygon) => polygon_intersects_extent(polygon, extent),
        Geometry::MultiPoint(multi) => multi.points.iter().any(|p| extent.contains(p.coord)),
        Geometry::MultiLineString(multi) => multi
            .lines
            .iter()
            .any(|line| line_intersects_extent(line, extent)),
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .any(|polygon| polygon_intersects_extent(polygon, extent)),
    }
}

fn geometry_intersects_line(geometry: &Geometry, line: &LineString) -> bool {
    if line.is_empty() {
        return false;
    }
    match geometry {
        Geometry::Point(p) => point_on_line(p.coord, line),
        Geometry::MultiPoint(multi) => multi.points.iter().any(|p| point_on_line(p.coord, line)),
        Geometry::LineString(other) => lines_intersect(other, line),
        Geometry::MultiLineString(multi) => {
            multi.lines.iter().any(|other| lines_intersect(other, line))
        }
        Geometry::Polygon(polygon) => line_intersects_polygon(line, polygon),
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .any(|polygon| line_intersects_polygon(line, polygon)),
    }
}

fn geometry_intersects(left: &Geometry, right: &Geometry) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    match left {
        Geometry::Point(p) => geometry_intersects_point(right, p.coord),
        Geometry::LineString(line) => geometry_intersects_line(right, line),
        Geometry::Polygon(polygon) => geometry_intersects_polygon(right, polygon),
        Geometry::MultiPoint(multi) => multi
            .points
            .iter()
            .any(|p| geometry_intersects_point(right, p.coord)),
        Geometry::MultiLineString(multi) => multi
            .lines
            .iter()
            .any(|line| geometry_intersects_line(right, line)),
        Geometry::MultiPolygon(multi) => multi
            .polygons
            .iter()
            .any(|polygon| geometry_intersects_polygon(right, polygon)),
    }
}

#[cfg(test)]
mod tests;
