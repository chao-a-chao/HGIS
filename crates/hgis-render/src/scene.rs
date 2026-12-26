//! 场景编译 v0（T0033）：图层 → 符号 → 绘制批次，含可见性/范围过滤与 `PreparedPrimitives` 缓存。
//!
//! 输入是「地图坐标（CRS 平面坐标，`f64`）」的图层与符号，输出是可直接绘制的
//! [`CompiledScene`]（一个或多个 [`SceneBatch`]，每个批次持有已上传 GPU 的
//! [`PreparedPrimitives`]）。编译步骤：
//!
//! 1. **排序**：按 `(z, 输入顺序)` 稳定排序，先添加/低 `z` 的图层在下层；
//! 2. **可见性**：`visible == false` 的图层不产生任何图元（计入 [`SceneStats::hidden_layers`]）；
//! 3. **投影**：用 [`Camera::world_to_screen`] 把地图坐标投影为屏幕像素坐标（左上原点、y 向下）；
//! 4. **范围过滤**：先以世界范围快速剔除（包围盒与视口外扩边距不相交），再按屏幕包围盒剔除；
//!    过滤边距 = [`SceneCompiler::cull_margin`] + 符号外扩（点半径/线半宽 + 1px AA）；
//! 5. **符号映射**：点 → 实例化圆点（纯色 + 直径）；线 → [`LineStyle`]（纯色 + 线宽，Miter/Butt）；
//!    面 → 纯色填充（外环 + 洞，去掉闭合重复点与相邻重复点）；
//! 6. **批次合并**：按管线顺序（面 → 线 → 点）贪心合并**连续**图层为同一批次。
//!    管线内固定按「面 → 圆角连接 → 连接 → 线段 → 点」绘制，因此只有几何类型在管线顺序上
//!    不回退的连续图层才能共享同一批次（同一批次内各管线缓冲按图层顺序追加，混合顺序与图层顺序一致）；
//!    若图层顺序出现回退（例如「点图层之后又有面图层」），则切分新批次，绘制时按批次顺序依次绘制，
//!    从而保证多图层叠加顺序正确；
//! 7. **缓存**：[`SceneCache`] 按 [`SceneKey`]（相机 + 编译器边距 + 各图层 `(id, data_version,
//!    visible, z, symbol)`）复用已编译结果，相机/数据/符号未变时不重新编译、不重新上传 GPU 缓冲。
//!
//! 已知边界（v0）：不做几何裁剪（跨越视口的长线段保留全部顶点，依赖 GPU 裁剪）；虚线仅参数占位
//! （见 [`crate::primitives`]）；面只支持纯色填充、不支持描边；栅格与文字由后续任务接入。

use std::collections::BTreeMap;

use hgis_core::{HgisError, Result};
use hgis_geom::{Coord, Extent, Geometry, LineString, Polygon};

use crate::camera::Camera;
use crate::primitives::geometry::{MIN_SEGMENT_LEN, validate_color};
use crate::primitives::{
    LineStyle, PointInstance, PreparedPrimitives, PrimitiveRenderer, PrimitiveScene,
};

/// 图层标识（稳定 ID，用于缓存键与批次元数据）。
pub type LayerId = u64;

/// 要素数据版本号（数据内容变化时由调用方递增，用于缓存失效）。
pub type DataVersion = u64;

/// 默认屏幕空间剔除边距（像素，含 1px 解析 AA 余量）。
pub const DEFAULT_CULL_MARGIN: f32 = 8.0;

/// 点符号：纯色圆点（`size` 为直径，像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointSymbol {
    /// 颜色（RGBA，0..=1）。
    pub color: [f32; 4],
    /// 直径（像素，> 0）。
    pub size: f32,
}

impl PointSymbol {
    /// 创建点符号并校验。
    pub fn new(color: [f32; 4], size: f32) -> Result<Self> {
        let symbol = Self { color, size };
        symbol.validate()?;
        Ok(symbol)
    }

    /// 校验颜色与直径。
    pub fn validate(&self) -> Result<()> {
        validate_color(self.color)?;
        if !self.size.is_finite() || self.size <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "点符号直径必须有限且 > 0，实际 {}",
                self.size
            )));
        }
        Ok(())
    }

    /// 屏幕外扩（半径 + 1px AA）。
    pub(crate) fn pad(&self) -> f32 {
        self.size * 0.5 + 1.0
    }
}

/// 线符号：纯色 + 线宽（像素；Miter 连接、Butt 端点、实线）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineSymbol {
    /// 颜色（RGBA，0..=1）。
    pub color: [f32; 4],
    /// 线宽（像素，> 0）。
    pub width: f32,
}

impl LineSymbol {
    /// 创建线符号并校验。
    pub fn new(color: [f32; 4], width: f32) -> Result<Self> {
        let symbol = Self { color, width };
        symbol.validate()?;
        Ok(symbol)
    }

    /// 校验颜色与线宽。
    pub fn validate(&self) -> Result<()> {
        validate_color(self.color)?;
        if !self.width.is_finite() || self.width <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "线符号宽度必须有限且 > 0，实际 {}",
                self.width
            )));
        }
        Ok(())
    }

    /// 转换为图元线样式（Miter/Butt/实线）。
    pub fn style(&self) -> Result<LineStyle> {
        LineStyle::new(self.width, self.color)
    }

    /// 屏幕外扩（半宽 + 1px AA）。
    pub(crate) fn pad(&self) -> f32 {
        self.width * 0.5 + 1.0
    }
}

/// 面符号：纯色填充。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolygonSymbol {
    /// 填充颜色（RGBA，0..=1）。
    pub fill: [f32; 4],
}

impl PolygonSymbol {
    /// 创建面符号并校验。
    pub fn new(fill: [f32; 4]) -> Result<Self> {
        let symbol = Self { fill };
        symbol.validate()?;
        Ok(symbol)
    }

    /// 校验填充颜色。
    pub fn validate(&self) -> Result<()> {
        validate_color(self.fill)
    }

    /// 屏幕外扩（1px AA）。
    pub(crate) fn pad(&self) -> f32 {
        1.0
    }
}

/// 图层符号（几何类型由符号决定）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LayerSymbol {
    /// 点图层（圆点）。
    Point(PointSymbol),
    /// 线图层（折线）。
    Line(LineSymbol),
    /// 面图层（纯色填充）。
    Polygon(PolygonSymbol),
}

impl From<hgis_map::SymbolSpec> for LayerSymbol {
    /// 将已校验的地图符号转换为场景符号，保留物理像素尺寸和非预乘 RGBA。
    fn from(spec: hgis_map::SymbolSpec) -> Self {
        use hgis_map::SingleSymbol;
        match spec.single() {
            SingleSymbol::Point { color, size } => Self::Point(PointSymbol { color, size }),
            SingleSymbol::Line { color, width } => Self::Line(LineSymbol { color, width }),
            SingleSymbol::Polygon { fill } => Self::Polygon(PolygonSymbol { fill }),
        }
    }
}

impl LayerSymbol {
    /// 校验符号参数。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Point(symbol) => symbol.validate(),
            Self::Line(symbol) => symbol.validate(),
            Self::Polygon(symbol) => symbol.validate(),
        }
    }

    /// 对应的图元类别。
    pub(crate) fn kind(&self) -> PrimitiveKind {
        match self {
            Self::Point(_) => PrimitiveKind::Point,
            Self::Line(_) => PrimitiveKind::Line,
            Self::Polygon(_) => PrimitiveKind::Polygon,
        }
    }

    /// 屏幕外扩（像素）。
    pub(crate) fn pad(&self) -> f32 {
        match self {
            Self::Point(symbol) => symbol.pad(),
            Self::Line(symbol) => symbol.pad(),
            Self::Polygon(symbol) => symbol.pad(),
        }
    }
}

/// 图元类别（与渲染管线对应），`rank` 为管线绘制顺序（面 → 线 → 点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrimitiveKind {
    Polygon,
    Line,
    Point,
}

impl PrimitiveKind {
    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::Polygon => 0,
            Self::Line => 1,
            Self::Point => 2,
        }
    }
}

/// 一个渲染图层：标识、可见性、绘制顺序、数据版本、符号与要素几何（地图坐标）。
///
/// 几何类型须与符号匹配（点符号配 `Point`/`MultiPoint`，线符号配 `LineString`/`MultiLineString`，
/// 面符号配 `Polygon`/`MultiPolygon`）；不匹配的要素不报错，计入 [`SceneStats::skipped`]。
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// 稳定图层 ID（用于缓存键与批次元数据）。
    pub id: LayerId,
    /// 图层名（仅元数据，不参与渲染）。
    pub name: String,
    /// 是否可见（`false` 时不产生任何图元）。
    pub visible: bool,
    /// 绘制顺序（小 `z` 在下层；相同 `z` 按输入顺序）。
    pub z: i32,
    /// 数据版本号（数据内容变化时递增，用于缓存失效）。
    pub data_version: DataVersion,
    /// 图层符号。
    pub symbol: LayerSymbol,
    /// 要素几何（地图坐标）。
    pub features: Vec<Geometry>,
}

impl Layer {
    /// 创建可见、`z = 0`、`data_version = 0` 的图层。
    pub fn new(
        id: LayerId,
        name: impl Into<String>,
        symbol: LayerSymbol,
        features: Vec<Geometry>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            visible: true,
            z: 0,
            data_version: 0,
            symbol,
            features,
        }
    }

    /// 设置可见性。
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// 设置绘制顺序。
    pub fn with_z(mut self, z: i32) -> Self {
        self.z = z;
        self
    }

    /// 设置数据版本号。
    pub fn with_data_version(mut self, data_version: DataVersion) -> Self {
        self.data_version = data_version;
        self
    }

    /// 校验符号参数（几何校验在编译时逐要素进行，非法要素计入 `skipped`）。
    pub fn validate(&self) -> Result<()> {
        self.symbol.validate()
    }
}

/// 屏幕空间裁剪矩形（像素坐标）。
#[derive(Debug, Clone, Copy)]
struct ClipRect {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl ClipRect {
    fn new(width: f32, height: f32, margin: f32) -> Self {
        Self {
            min_x: -margin,
            min_y: -margin,
            max_x: width + margin,
            max_y: height + margin,
        }
    }

    fn contains(&self, point: [f32; 2]) -> bool {
        point[0] >= self.min_x
            && point[0] <= self.max_x
            && point[1] >= self.min_y
            && point[1] <= self.max_y
    }

    fn intersects_bbox(&self, bbox: [f32; 4]) -> bool {
        bbox[0] <= self.max_x
            && bbox[2] >= self.min_x
            && bbox[1] <= self.max_y
            && bbox[3] >= self.min_y
    }
}

/// 单个几何部件的编译结果（用于要素级聚合）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartOutcome {
    /// 已产生图元。
    Compiled,
    /// 被范围过滤剔除。
    Culled,
    /// 空/退化/坐标非法/类型不匹配，跳过。
    Skipped,
}

impl PartOutcome {
    /// 多部件聚合：`Compiled` 优先，其次 `Culled`，最后 `Skipped`。
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Compiled, _) | (_, Self::Compiled) => Self::Compiled,
            (Self::Culled, _) | (_, Self::Culled) => Self::Culled,
            _ => Self::Skipped,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct FeatureCounters {
    compiled: usize,
    culled: usize,
    skipped: usize,
}

fn bbox_is_finite(bbox: &Extent) -> bool {
    bbox.min_x.is_finite()
        && bbox.min_y.is_finite()
        && bbox.max_x.is_finite()
        && bbox.max_y.is_finite()
}

fn screen_bbox(points: &[[f32; 2]]) -> Option<[f32; 4]> {
    let first = points.first()?;
    let mut bbox = [first[0], first[1], first[0], first[1]];
    for &point in points.iter().skip(1) {
        bbox[0] = bbox[0].min(point[0]);
        bbox[1] = bbox[1].min(point[1]);
        bbox[2] = bbox[2].max(point[0]);
        bbox[3] = bbox[3].max(point[1]);
    }
    Some(bbox)
}

fn union_bbox(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// 视口对应的世界范围，按 `margin_px` 外扩（相机旋转时 `visible_extent` 已是保守外包框）。
fn visible_world_clip(camera: &Camera, margin_px: f32) -> Option<Extent> {
    let extent = camera.visible_extent()?;
    let margin = f64::from(margin_px) / camera.scale();
    Extent::new(
        extent.min_x - margin,
        extent.min_y - margin,
        extent.max_x + margin,
        extent.max_y + margin,
    )
    .ok()
}

/// 投影单个坐标到屏幕（坐标非有限或投影结果非有限时返回 `None`）。
fn project_coord(camera: &Camera, coord: Coord) -> Option<[f32; 2]> {
    if !coord.x.is_finite() || !coord.y.is_finite() {
        return None;
    }
    let (sx, sy) = camera.world_to_screen(coord.x, coord.y);
    if !sx.is_finite() || !sy.is_finite() {
        return None;
    }
    Some([sx as f32, sy as f32])
}

/// 投影折线全部顶点；任一坐标非法返回 `None`。
fn project_line(camera: &Camera, line: &LineString) -> Option<Vec<[f32; 2]>> {
    let mut points = Vec::with_capacity(line.coords.len());
    for &coord in &line.coords {
        points.push(project_coord(camera, coord)?);
    }
    Some(points)
}

/// 投影面环：去掉相邻重复点与闭合重复点（首尾相同）。
fn project_ring(camera: &Camera, ring: &LineString) -> Option<Vec<[f32; 2]>> {
    let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(ring.coords.len());
    for &coord in &ring.coords {
        let point = project_coord(camera, coord)?;
        if let Some(last) = dedup.last() {
            let dx = point[0] - last[0];
            let dy = point[1] - last[1];
            if dx.hypot(dy) < MIN_SEGMENT_LEN {
                continue;
            }
        }
        dedup.push(point);
    }
    if dedup.len() >= 2 {
        let first = dedup[0];
        let last = dedup[dedup.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) < MIN_SEGMENT_LEN {
            dedup.pop();
        }
    }
    Some(dedup)
}

fn compile_point(
    scene: &mut PrimitiveScene,
    camera: &Camera,
    clip: &ClipRect,
    coord: Coord,
    symbol: PointSymbol,
) -> Result<PartOutcome> {
    let Some(point) = project_coord(camera, coord) else {
        return Ok(PartOutcome::Skipped);
    };
    if !clip.contains(point) {
        return Ok(PartOutcome::Culled);
    }
    // 符号已在 `compile_layer` 校验，坐标由 `project_coord` 保证有限；批量路径跳过逐点校验。
    scene.push_point_unchecked(PointInstance {
        color: symbol.color,
        position: point,
        size: symbol.size,
        rotation: 0.0,
    });
    Ok(PartOutcome::Compiled)
}

fn compile_line(
    scene: &mut PrimitiveScene,
    camera: &Camera,
    clip: &ClipRect,
    line: &LineString,
    style: LineStyle,
) -> Result<PartOutcome> {
    let Some(points) = project_line(camera, line) else {
        return Ok(PartOutcome::Skipped);
    };
    if points.len() < 2 {
        return Ok(PartOutcome::Skipped);
    }
    let Some(bbox) = screen_bbox(&points) else {
        return Ok(PartOutcome::Skipped);
    };
    if !clip.intersects_bbox(bbox) {
        return Ok(PartOutcome::Culled);
    }
    // 样式已在 `compile_layer` 校验，坐标由 `project_line` 保证有限；批量路径跳过逐条校验。
    scene.push_line_unchecked(points, style);
    Ok(PartOutcome::Compiled)
}

fn compile_polygon(
    scene: &mut PrimitiveScene,
    camera: &Camera,
    clip: &ClipRect,
    polygon: &Polygon,
    fill: [f32; 4],
) -> Result<PartOutcome> {
    let Some(exterior) = project_ring(camera, &polygon.exterior) else {
        return Ok(PartOutcome::Skipped);
    };
    if exterior.len() < 3 {
        return Ok(PartOutcome::Skipped);
    }
    let mut holes = Vec::with_capacity(polygon.interiors.len());
    for ring in &polygon.interiors {
        let Some(hole) = project_ring(camera, ring) else {
            return Ok(PartOutcome::Skipped);
        };
        if hole.len() >= 3 {
            holes.push(hole);
        }
    }
    let Some(mut bbox) = screen_bbox(&exterior) else {
        return Ok(PartOutcome::Skipped);
    };
    for hole in &holes {
        if let Some(hole_bbox) = screen_bbox(hole) {
            bbox = union_bbox(bbox, hole_bbox);
        }
    }
    if !clip.intersects_bbox(bbox) {
        return Ok(PartOutcome::Culled);
    }
    scene.push_polygon(exterior, holes, fill)?;
    Ok(PartOutcome::Compiled)
}

/// 编译单个图层传入的全部或选中要素到 `scene`（图元按输入顺序追加）。
fn compile_layer<'a>(
    symbol: LayerSymbol,
    features: impl Iterator<Item = &'a Geometry>,
    camera: &Camera,
    viewport: (f32, f32),
    cull_margin: f32,
    scene: &mut PrimitiveScene,
    counters: &mut FeatureCounters,
) -> Result<()> {
    symbol.validate()?;
    let kind = symbol.kind();
    let margin = cull_margin + symbol.pad();
    let clip = ClipRect::new(viewport.0, viewport.1, margin);
    let world_clip = visible_world_clip(camera, margin);
    let line_style = match symbol {
        LayerSymbol::Line(line) => Some(line.style()?),
        _ => None,
    };

    for geometry in features {
        // 世界范围快速剔除（仅在包围盒有限时使用，避免把非法坐标误判为范围外）
        if let Some(bbox) = geometry.bbox() {
            if bbox_is_finite(&bbox) {
                if let Some(world_clip) = &world_clip {
                    if !world_clip.intersects(&bbox) {
                        counters.culled += 1;
                        continue;
                    }
                }
            }
        }

        let outcome = match (kind, geometry) {
            (PrimitiveKind::Point, Geometry::Point(point)) => compile_point(
                scene,
                camera,
                &clip,
                point.coord,
                match symbol {
                    LayerSymbol::Point(s) => s,
                    _ => return Err(HgisError::Internal("点图层符号缺失".to_string())),
                },
            )?,
            (PrimitiveKind::Point, Geometry::MultiPoint(multi)) => {
                let mut aggregate = PartOutcome::Skipped;
                for point in &multi.points {
                    let outcome = compile_point(
                        scene,
                        camera,
                        &clip,
                        point.coord,
                        match symbol {
                            LayerSymbol::Point(s) => s,
                            _ => return Err(HgisError::Internal("点图层符号缺失".to_string())),
                        },
                    )?;
                    aggregate = aggregate.merge(outcome);
                }
                aggregate
            }
            (PrimitiveKind::Line, Geometry::LineString(line)) => {
                let style = match line_style {
                    Some(style) => style,
                    None => return Err(HgisError::Internal("线图层样式缺失".to_string())),
                };
                compile_line(scene, camera, &clip, line, style)?
            }
            (PrimitiveKind::Line, Geometry::MultiLineString(multi)) => {
                let style = match line_style {
                    Some(style) => style,
                    None => return Err(HgisError::Internal("线图层样式缺失".to_string())),
                };
                let mut aggregate = PartOutcome::Skipped;
                for line in &multi.lines {
                    let outcome = compile_line(scene, camera, &clip, line, style)?;
                    aggregate = aggregate.merge(outcome);
                }
                aggregate
            }
            (PrimitiveKind::Polygon, Geometry::Polygon(polygon)) => {
                let fill = match symbol {
                    LayerSymbol::Polygon(s) => s.fill,
                    _ => return Err(HgisError::Internal("面图层符号缺失".to_string())),
                };
                compile_polygon(scene, camera, &clip, polygon, fill)?
            }
            (PrimitiveKind::Polygon, Geometry::MultiPolygon(multi)) => {
                let fill = match symbol {
                    LayerSymbol::Polygon(s) => s.fill,
                    _ => return Err(HgisError::Internal("面图层符号缺失".to_string())),
                };
                let mut aggregate = PartOutcome::Skipped;
                for polygon in &multi.polygons {
                    let outcome = compile_polygon(scene, camera, &clip, polygon, fill)?;
                    aggregate = aggregate.merge(outcome);
                }
                aggregate
            }
            // 符号与几何类型不匹配
            _ => PartOutcome::Skipped,
        };

        match outcome {
            PartOutcome::Compiled => counters.compiled += 1,
            PartOutcome::Culled => counters.culled += 1,
            PartOutcome::Skipped => counters.skipped += 1,
        }
    }
    Ok(())
}

/// 图元数量（按渲染管线分组）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrimitiveCounts {
    /// 面顶点数。
    pub polygon_vertices: u32,
    /// 圆角连接（点实例）数。
    pub round_joins: u32,
    /// 斜切/尖角连接实例数。
    pub joins: u32,
    /// 线段实例数。
    pub segments: u32,
    /// 点实例数。
    pub points: u32,
}

impl PrimitiveCounts {
    pub(crate) fn from_counts(counts: (u32, u32, u32, u32, u32)) -> Self {
        Self {
            polygon_vertices: counts.0,
            round_joins: counts.1,
            joins: counts.2,
            segments: counts.3,
            points: counts.4,
        }
    }

    /// draw call 数：非空的管线组数量（每批次分别计数）。
    pub fn draw_calls(&self) -> u32 {
        [
            self.polygon_vertices > 0,
            self.round_joins > 0,
            self.joins > 0,
            self.segments > 0,
            self.points > 0,
        ]
        .into_iter()
        .filter(|&non_empty| non_empty)
        .count() as u32
    }

    /// 图元总数（顶点 + 实例）。
    pub fn total(&self) -> u32 {
        self.polygon_vertices + self.round_joins + self.joins + self.segments + self.points
    }

    pub(crate) fn add(&mut self, other: &Self) {
        self.polygon_vertices += other.polygon_vertices;
        self.round_joins += other.round_joins;
        self.joins += other.joins;
        self.segments += other.segments;
        self.points += other.points;
    }
}

/// 场景编译统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SceneStats {
    /// 输入图层总数（含隐藏图层）。
    pub layers: usize,
    /// 可见图层数。
    pub visible_layers: usize,
    /// 隐藏图层数（未产生图元）。
    pub hidden_layers: usize,
    /// 生成的批次数（空批次已丢弃）。
    pub batches: usize,
    /// 总 draw call 数（各批次非空管线组之和）。
    pub draw_calls: u32,
    /// 编译成功的要素数（通过符号/坐标校验并产生图元）。
    pub features: usize,
    /// 因范围过滤剔除的要素数。
    pub culled: usize,
    /// 因空/退化/坐标非法/类型不匹配跳过的要素数。
    pub skipped: usize,
    /// 图元数量合计。
    pub counts: PrimitiveCounts,
}

/// 编译后的绘制批次：一个已上传 GPU 的图元集合 + 它包含的图层与图元统计。
#[derive(Debug)]
pub struct SceneBatch {
    // 字段在模块外只读访问（LOD 合成批次时构造）
    prepared: PreparedPrimitives,
    layer_ids: Vec<LayerId>,
    counts: PrimitiveCounts,
}

impl SceneBatch {
    /// 由已准备的图元与统计构造批次（LOD 合成场景使用）。
    pub(crate) fn new(
        prepared: PreparedPrimitives,
        layer_ids: Vec<LayerId>,
        counts: PrimitiveCounts,
    ) -> Self {
        Self {
            prepared,
            layer_ids,
            counts,
        }
    }

    /// 已上传 GPU 的图元批次。
    pub fn prepared(&self) -> &PreparedPrimitives {
        &self.prepared
    }

    /// 本批次合并的图层 ID（按绘制顺序）。
    pub fn layer_ids(&self) -> &[LayerId] {
        &self.layer_ids
    }

    /// 本批次图元数量。
    pub fn counts(&self) -> PrimitiveCounts {
        self.counts
    }

    /// 本批次的 draw call 数（非空管线组数量）。
    pub fn draw_calls(&self) -> u32 {
        self.counts.draw_calls()
    }

    /// 本批次 GPU 顶点/实例缓冲占用字节数（各缓冲容量之和）。
    pub fn gpu_bytes(&self) -> u64 {
        self.prepared.gpu_bytes()
    }
}

/// 编译结果：按绘制顺序排列的批次（空批次已丢弃）。
#[derive(Debug)]
pub struct CompiledScene {
    batches: Vec<SceneBatch>,
    stats: SceneStats,
}

impl CompiledScene {
    /// 空场景（无批次、零统计）。
    pub fn empty() -> Self {
        Self {
            batches: Vec::new(),
            stats: SceneStats::default(),
        }
    }

    /// 是否没有任何可绘制批次。
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// 全部批次（按绘制顺序）。
    pub fn batches(&self) -> &[SceneBatch] {
        &self.batches
    }

    /// 编译统计。
    pub fn stats(&self) -> &SceneStats {
        &self.stats
    }

    /// 总 draw call 数。
    pub fn draw_calls(&self) -> u32 {
        self.stats.draw_calls
    }

    /// 全部批次 GPU 缓冲占用字节数（估算显存；不含驱动对齐/交换链）。
    pub fn gpu_bytes(&self) -> u64 {
        self.batches.iter().map(SceneBatch::gpu_bytes).sum()
    }

    /// 在已开启的渲染通道中按批次顺序绘制全部图元（调用方需已设置视口 uniform）。
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, renderer: &'a PrimitiveRenderer) {
        for batch in &self.batches {
            batch.prepared.draw(pass, renderer);
        }
    }
}

struct PendingBatch {
    last_kind: PrimitiveKind,
    scene: PrimitiveScene,
    layer_ids: Vec<LayerId>,
}

fn flush_batch(
    batch: PendingBatch,
    device: &wgpu::Device,
    batches: &mut Vec<SceneBatch>,
    stats: &mut SceneStats,
) -> Result<()> {
    if batch.scene.is_empty() {
        return Ok(());
    }
    let prepared = PreparedPrimitives::prepare(device, &batch.scene)?;
    if prepared.is_empty() {
        return Ok(());
    }
    let counts = PrimitiveCounts::from_counts(prepared.counts());
    stats.draw_calls += counts.draw_calls();
    stats.counts.add(&counts);
    batches.push(SceneBatch {
        prepared,
        layer_ids: batch.layer_ids,
        counts,
    });
    Ok(())
}

/// 场景编译器：把图层（地图坐标 + 符号）编译为按批次组织的 GPU 图元。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneCompiler {
    cull_margin: f32,
}

impl Default for SceneCompiler {
    fn default() -> Self {
        Self {
            cull_margin: DEFAULT_CULL_MARGIN,
        }
    }
}

impl SceneCompiler {
    /// 创建编译器（默认剔除边距 [`DEFAULT_CULL_MARGIN`]）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建编译器并指定屏幕空间剔除边距（像素，须有限且 ≥ 0）。
    pub fn with_cull_margin(cull_margin: f32) -> Result<Self> {
        if !cull_margin.is_finite() || cull_margin < 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "剔除边距必须有限且 ≥ 0，实际 {cull_margin}"
            )));
        }
        Ok(Self { cull_margin })
    }

    /// 当前剔除边距（像素）。
    pub fn cull_margin(&self) -> f32 {
        self.cull_margin
    }

    /// 编译全部图层为批次（按 `(z, 输入顺序)` 排序，隐藏图层跳过，空批次丢弃）。
    pub fn compile(
        &self,
        device: &wgpu::Device,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<CompiledScene> {
        let viewport_f = camera.viewport();
        let viewport = (viewport_f[0] as f32, viewport_f[1] as f32);

        let mut order: Vec<usize> = (0..layers.len()).collect();
        order.sort_by_key(|&index| (layers[index].z, index));

        let mut stats = SceneStats {
            layers: layers.len(),
            ..SceneStats::default()
        };
        let mut batches: Vec<SceneBatch> = Vec::new();
        let mut current: Option<PendingBatch> = None;

        for &index in &order {
            let layer = &layers[index];
            layer.validate()?;
            if !layer.visible {
                stats.hidden_layers += 1;
                continue;
            }
            stats.visible_layers += 1;

            let kind = layer.symbol.kind();
            let can_merge = match &current {
                Some(batch) => batch.last_kind.rank() <= kind.rank(),
                None => false,
            };
            if !can_merge {
                if let Some(batch) = current.take() {
                    flush_batch(batch, device, &mut batches, &mut stats)?;
                }
                current = Some(PendingBatch {
                    last_kind: kind,
                    scene: PrimitiveScene::new(),
                    layer_ids: Vec::new(),
                });
            }

            if let Some(batch) = current.as_mut() {
                batch.last_kind = kind;
                batch.layer_ids.push(layer.id);
                let mut counters = FeatureCounters::default();
                compile_layer(
                    layer.symbol,
                    layer.features.iter(),
                    camera,
                    viewport,
                    self.cull_margin,
                    &mut batch.scene,
                    &mut counters,
                )?;
                stats.features += counters.compiled;
                stats.culled += counters.culled;
                stats.skipped += counters.skipped;
            }
        }

        if let Some(batch) = current.take() {
            flush_batch(batch, device, &mut batches, &mut stats)?;
        }
        stats.batches = batches.len();
        Ok(CompiledScene { batches, stats })
    }

    /// 在所有底图批次之后追加选择图元，复用相机、裁剪与多部件处理。
    /// 只访问选中行，忽略当前不可绘制的行，不因隐藏或视口变化改写选择计数。
    fn append_highlight(
        &self,
        device: &wgpu::Device,
        layers: &[Layer],
        camera: &Camera,
        selected: &BTreeMap<LayerId, Vec<u64>>,
        scene: &mut CompiledScene,
    ) -> Result<()> {
        let [w, h] = camera.viewport();
        let mut batch = PendingBatch {
            last_kind: PrimitiveKind::Point,
            scene: PrimitiveScene::new(),
            layer_ids: Vec::new(),
        };
        let cyan = [0., 1., 1., 1.];
        for layer in layers.iter().filter(|layer| layer.visible) {
            let Some(ids) = selected.get(&layer.id) else {
                continue;
            };
            let symbol = match layer.symbol {
                LayerSymbol::Point(s) => LayerSymbol::Point(PointSymbol::new(cyan, s.size + 4.)?),
                LayerSymbol::Line(s) => LayerSymbol::Line(LineSymbol::new(cyan, s.width + 2.)?),
                LayerSymbol::Polygon(_) => {
                    LayerSymbol::Polygon(PolygonSymbol::new([0., 1., 1., 0.4])?)
                }
            };
            let features = ids
                .iter()
                .filter_map(|&id| layer.features.get(usize::try_from(id).ok()?));
            let mut counters = FeatureCounters::default();
            compile_layer(
                symbol,
                features,
                camera,
                (w as f32, h as f32),
                self.cull_margin,
                &mut batch.scene,
                &mut counters,
            )?;
            if counters.compiled > 0 {
                batch.layer_ids.push(layer.id);
            }
        }
        flush_batch(batch, device, &mut scene.batches, &mut scene.stats)?;
        scene.stats.batches = scene.batches.len();
        Ok(())
    }

    /// 把已构建的屏幕空间图元场景直接编译为单批次场景（上传 GPU；空场景返回空结果）。
    ///
    /// 供 LOD 瓦片复用：瓦片几何已裁剪/简化/投影，这里只做图元校验、GPU 缓冲准备与统计汇总。
    pub fn compile_primitive_scene(
        &self,
        device: &wgpu::Device,
        scene: &PrimitiveScene,
        layer_id: LayerId,
    ) -> Result<CompiledScene> {
        let mut stats = SceneStats {
            layers: 1,
            visible_layers: 1,
            ..SceneStats::default()
        };
        let mut batches = Vec::new();
        flush_batch(
            PendingBatch {
                last_kind: PrimitiveKind::Point,
                scene: scene.clone(),
                layer_ids: vec![layer_id],
            },
            device,
            &mut batches,
            &mut stats,
        )?;
        stats.batches = batches.len();
        Ok(CompiledScene { batches, stats })
    }
}

/// 缓存键：相机 + 编译器边距 + 各图层 `(id, data_version, visible, z, symbol)`。
#[derive(Debug, Clone, PartialEq)]
struct SceneKey {
    camera: Camera,
    cull_margin_bits: u32,
    layers: Vec<LayerKey>,
}

#[derive(Debug, Clone, PartialEq)]
struct LayerKey {
    id: LayerId,
    data_version: DataVersion,
    visible: bool,
    z: i32,
    symbol: LayerSymbol,
}

impl SceneKey {
    fn new(compiler: &SceneCompiler, layers: &[Layer], camera: &Camera) -> Self {
        Self {
            camera: camera.clone(),
            cull_margin_bits: compiler.cull_margin.to_bits(),
            layers: layers
                .iter()
                .map(|layer| LayerKey {
                    id: layer.id,
                    data_version: layer.data_version,
                    visible: layer.visible,
                    z: layer.z,
                    symbol: layer.symbol,
                })
                .collect(),
        }
    }
}

/// 场景缓存统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SceneCacheStats {
    /// 重新编译次数。
    pub compiles: u64,
    /// 缓存命中次数（未重新编译）。
    pub hits: u64,
    /// 当前缓存的批次数。
    pub batches: usize,
    /// 当前缓存的总 draw call 数。
    pub draw_calls: u32,
}

/// 场景缓存：按 [`SceneKey`] 复用已编译的 [`CompiledScene`]，避免每帧重建与重新上传 GPU 缓冲。
///
/// 相机（平移/缩放/旋转/视口）或任一图层的 `data_version`/`visible`/`z`/`symbol` 变化时重新编译；
/// 新增或删除图层、通过 [`Self::set_highlight`] 改变选择也会触发重新编译。
#[derive(Debug, Default)]
pub struct SceneCache {
    // 选择属于地图状态，不能随 GPU 批次失效一起清除。
    highlight: BTreeMap<LayerId, Vec<u64>>,
    key: Option<SceneKey>,
    scene: Option<CompiledScene>,
    compiles: u64,
    hits: u64,
}

impl SceneCache {
    /// 创建空缓存。
    pub fn new() -> Self {
        Self::default()
    }

    /// 从会话的 selected 映射替换高亮，返回选择是否变化。空映射清除高亮。
    /// 行号以图层原始要素顺序为准，空几何须保留行位。
    pub fn set_highlight(&mut self, selected: &BTreeMap<LayerId, Vec<u64>>) -> bool {
        if &self.highlight == selected {
            return false;
        }
        let mut normalized = selected.clone();
        normalized.retain(|_, ids| {
            ids.sort_unstable();
            ids.dedup();
            !ids.is_empty()
        });
        if self.highlight == normalized {
            return false;
        }
        self.highlight = normalized;
        self.invalidate();
        true
    }

    /// 当前缓存的场景（尚未编译时为 `None`）。
    pub fn scene(&self) -> Option<&CompiledScene> {
        self.scene.as_ref()
    }

    /// 缓存统计。
    pub fn stats(&self) -> SceneCacheStats {
        SceneCacheStats {
            compiles: self.compiles,
            hits: self.hits,
            batches: self.scene.as_ref().map_or(0, |scene| scene.batches.len()),
            draw_calls: self.scene.as_ref().map_or(0, |scene| scene.draw_calls()),
        }
    }

    /// 主动失效（下次 [`Self::update`] 必定重新编译）；保留累计统计。
    pub fn invalidate(&mut self) {
        self.key = None;
        self.scene = None;
    }

    /// 按当前图层与相机更新缓存：键未变化时直接复用，否则重新编译并上传 GPU 缓冲。
    pub fn update<'a>(
        &'a mut self,
        device: &wgpu::Device,
        compiler: &SceneCompiler,
        layers: &[Layer],
        camera: &Camera,
    ) -> Result<&'a CompiledScene> {
        let key = SceneKey::new(compiler, layers, camera);
        if self.key.as_ref() == Some(&key) && self.scene.is_some() {
            self.hits += 1;
        } else {
            let mut scene = compiler.compile(device, layers, camera)?;
            if !self.highlight.is_empty() {
                compiler.append_highlight(device, layers, camera, &self.highlight, &mut scene)?;
            }
            self.key = Some(key);
            self.scene = Some(scene);
            self.compiles += 1;
        }
        match self.scene.as_ref() {
            Some(scene) => Ok(scene),
            None => Err(HgisError::Internal("场景缓存更新后场景缺失".to_string())),
        }
    }
}

#[cfg(test)]
mod tests;
