//! 瓦片构建：按瓦片范围筛选要素 → 裁剪 → 简化 → 世界坐标几何（[`TileGeometry`]），并可直接生成
//! 可上传 GPU 的 [`PrimitiveScene`]（屏幕像素坐标，给定相机与符号）。
//!
//! 瓦片几何在世界坐标（`f64`）中保存，不依赖相机；同一瓦片在不同相机（平移/缩放）下可复用。

use std::collections::HashMap;

use hgis_core::Result;
use hgis_geom::{Coord, Extent, Geometry, LineString, Point, Polygon};

use crate::camera::Camera;
use crate::lod::clip::{clip_line, clip_polygon};
use crate::lod::quadtree::{QuadKey, RootBounds};
use crate::lod::simplify::{simplify_line, simplify_polygon};
use crate::primitives::geometry::MIN_SEGMENT_LEN;
use crate::primitives::{PointInstance, PrimitiveScene};
use crate::scene::{CompiledScene, DataVersion, Layer, LayerSymbol, SceneCompiler};

/// 瓦片构建错误（缓存/读取时区分「不存在」与「损坏」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileError {
    /// 瓦片尚未构建。
    NotFound,
    /// 缓存文件损坏（魔数/版本/校验和/指纹/结构不一致）。
    Corrupt(String),
}

impl std::fmt::Display for TileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "瓦片不存在"),
            Self::Corrupt(reason) => write!(f, "瓦片缓存损坏: {reason}"),
        }
    }
}

impl std::error::Error for TileError {}

/// 数据源指纹（用于磁盘缓存失效）：源标识 + 数据版本 + 根范围/瓦片边长 + 构建参数。
#[derive(Debug, Clone, PartialEq)]
pub struct TileFingerprint {
    /// 数据源标识（如文件路径、图层 ID）。
    pub source: String,
    /// 数据版本号（数据内容变化时递增）。
    pub data_version: DataVersion,
    /// 根范围与瓦片边长（世界范围）。
    pub root: RootBounds,
    /// 简化容差（世界单位，0 表示不简化）。
    pub simplify_tolerance: f64,
}

impl TileFingerprint {
    /// 构造指纹。
    pub fn new(
        source: impl Into<String>,
        data_version: DataVersion,
        root: RootBounds,
        simplify_tolerance: f64,
    ) -> Self {
        Self {
            source: source.into(),
            data_version,
            root,
            simplify_tolerance,
        }
    }

    /// 与瓦片键混合成 64 位 FNV-1a 哈希（磁盘缓存文件名用）。
    pub fn digest(&self, key: QuadKey) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |bytes: &[u8]| {
            for &byte in bytes {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(self.source.as_bytes());
        mix(&self.data_version.to_le_bytes());
        for value in [
            self.root.extent().min_x,
            self.root.extent().min_y,
            self.root.extent().max_x,
            self.root.extent().max_y,
            self.root.tile_size(),
            self.simplify_tolerance,
        ] {
            mix(&value.to_bits().to_le_bytes());
        }
        mix(&key.level.to_le_bytes());
        mix(&key.x.to_le_bytes());
        mix(&key.y.to_le_bytes());
        hash
    }
}

/// 瓦片内的裁剪/简化后几何（世界坐标）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TileGeometry {
    /// 点要素（瓦片范围内）。
    pub points: Vec<Point>,
    /// 折线要素（裁剪后可能为多段）。
    pub lines: Vec<LineString>,
    /// 面要素（裁剪后可能为多个部件）。
    pub polygons: Vec<Polygon>,
}

impl TileGeometry {
    /// 是否不含任何几何。
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.lines.is_empty() && self.polygons.is_empty()
    }

    /// 顶点总数。
    pub fn num_coords(&self) -> usize {
        self.points.len()
            + self.lines.iter().map(LineString::len).sum::<usize>()
            + self
                .polygons
                .iter()
                .flat_map(Polygon::rings)
                .map(LineString::len)
                .sum::<usize>()
    }
}

/// 单个瓦片的构建统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TileBuildStats {
    /// 输入要素数（与符号类型不匹配的几何不计入）。
    pub input: usize,
    /// 落在瓦片范围内的要素数。
    pub selected: usize,
    /// 裁剪后丢弃（退化/完全落在瓦片外）的要素数。
    pub dropped: usize,
    /// 简化前顶点数。
    pub coords_before: usize,
    /// 简化后顶点数。
    pub coords_after: usize,
    /// 输出部件数（点 + 线 + 面）。
    pub parts: usize,
}

/// 瓦片几何 + 构建统计。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TileData {
    /// 裁剪/简化后几何。
    pub geometry: TileGeometry,
    /// 构建统计。
    pub stats: TileBuildStats,
}

fn line_parts(line: &LineString, rect: &Extent, tolerance: f64) -> Vec<LineString> {
    let mut parts = Vec::new();
    for segment in clip_line(line, rect) {
        let simplified = simplify_line(&LineString::new(segment), tolerance);
        if simplified.len() >= 2 {
            parts.push(simplified);
        }
    }
    parts
}

fn polygon_parts(polygon: &Polygon, rect: &Extent, tolerance: f64) -> Vec<Polygon> {
    let mut parts = Vec::new();
    // 先按原始精度裁剪，再简化（简化在瓦片内更安全：避免简化把穿越边界的形状拉偏）
    let clipped = clip_polygon(polygon, rect);
    if let Some(clipped) = clipped {
        let simplified = simplify_polygon(&clipped, tolerance);
        let exterior = &simplified.exterior;
        let mut coords = exterior.coords.clone();
        while coords.len() > 1 && coords[0] == coords[coords.len() - 1] {
            coords.pop();
        }
        if coords.len() >= 3 {
            let polygon = Polygon::with_interiors(LineString::new(coords), simplified.interiors);
            parts.push(polygon);
        }
    }
    parts
}

/// 按瓦片范围从几何集合构建瓦片几何（筛选 → 裁剪 → 简化）。
///
/// - 点：落在瓦片范围内保留；
/// - 线：Liang-Barsky 裁剪为瓦片子段，再按 `simplify_tolerance`（世界单位）简化；
/// - 面：Sutherland-Hodgman 裁剪（保留洞），再简化；
/// - `simplify_tolerance <= 0` 不简化；坐标非有限的要素跳过。
pub fn build_tile(
    root: &RootBounds,
    key: QuadKey,
    features: &[Geometry],
    simplify_tolerance: f64,
) -> TileData {
    let rect = root.tile_extent(key);
    let tolerance = if simplify_tolerance.is_finite() && simplify_tolerance > 0.0 {
        simplify_tolerance
    } else {
        0.0
    };
    let mut geometry = TileGeometry::default();
    let mut stats = TileBuildStats::default();
    let mut before = 0usize;

    for feature in features {
        match feature {
            Geometry::Point(point) => {
                stats.input += 1;
                if !point.coord.is_finite() {
                    stats.dropped += 1;
                    continue;
                }
                if rect.contains(point.coord) {
                    stats.selected += 1;
                    before += 1;
                    geometry.points.push(*point);
                }
            }
            Geometry::MultiPoint(multi) => {
                stats.input += 1;
                let mut any = false;
                for point in &multi.points {
                    if !point.coord.is_finite() {
                        continue;
                    }
                    if rect.contains(point.coord) {
                        any = true;
                        before += 1;
                        geometry.points.push(*point);
                    }
                }
                if any {
                    stats.selected += 1;
                }
            }
            Geometry::LineString(line) => {
                stats.input += 1;
                if !line.coords.iter().all(|coord| coord.is_finite()) {
                    stats.dropped += 1;
                    continue;
                }
                if let Some(bbox) = line.bbox()
                    && !bbox.intersects(&rect)
                {
                    continue;
                }
                stats.selected += 1;
                before += line.len();
                let parts = line_parts(line, &rect, tolerance);
                if parts.is_empty() {
                    stats.dropped += 1;
                }
                geometry.lines.extend(parts);
            }
            Geometry::MultiLineString(multi) => {
                stats.input += 1;
                let mut any = false;
                for line in &multi.lines {
                    if !line.coords.iter().all(|coord| coord.is_finite()) {
                        continue;
                    }
                    if let Some(bbox) = line.bbox()
                        && !bbox.intersects(&rect)
                    {
                        continue;
                    }
                    any = true;
                    before += line.len();
                    geometry.lines.extend(line_parts(line, &rect, tolerance));
                }
                if any {
                    stats.selected += 1;
                }
            }
            Geometry::Polygon(polygon) => {
                stats.input += 1;
                if !polygon_ring_coords(polygon)
                    .iter()
                    .all(|coord| coord.is_finite())
                {
                    stats.dropped += 1;
                    continue;
                }
                if let Some(bbox) = polygon.bbox()
                    && !bbox.intersects(&rect)
                {
                    continue;
                }
                stats.selected += 1;
                before += polygon.rings().map(LineString::len).sum::<usize>();
                let parts = polygon_parts(polygon, &rect, tolerance);
                if parts.is_empty() {
                    stats.dropped += 1;
                }
                geometry.polygons.extend(parts);
            }
            Geometry::MultiPolygon(multi) => {
                stats.input += 1;
                let mut any = false;
                for polygon in &multi.polygons {
                    if !polygon_ring_coords(polygon)
                        .iter()
                        .all(|coord| coord.is_finite())
                    {
                        continue;
                    }
                    if let Some(bbox) = polygon.bbox()
                        && !bbox.intersects(&rect)
                    {
                        continue;
                    }
                    any = true;
                    before += polygon.rings().map(LineString::len).sum::<usize>();
                    geometry
                        .polygons
                        .extend(polygon_parts(polygon, &rect, tolerance));
                }
                if any {
                    stats.selected += 1;
                }
            }
        }
    }

    let after = geometry.num_coords();
    stats.coords_before = before;
    stats.coords_after = after;
    stats.parts = geometry.points.len() + geometry.lines.len() + geometry.polygons.len();
    TileData { geometry, stats }
}

fn polygon_ring_coords(polygon: &Polygon) -> Vec<Coord> {
    let mut coords = polygon.exterior.coords.clone();
    for ring in &polygon.interiors {
        coords.extend_from_slice(&ring.coords);
    }
    coords
}

/// 预计算的相机投影参数：与 [`Camera::world_to_screen`] 同一公式，但把 `sin/cos` 与视口半宽高
/// 提到循环外，逐顶点只做乘加（世界 → 屏幕像素）。
#[derive(Debug, Clone, Copy)]
struct Projector {
    cos: f64,
    sin: f64,
    scale: f64,
    center_x: f64,
    center_y: f64,
    half_width: f64,
    half_height: f64,
}

impl Projector {
    fn new(camera: &Camera) -> Self {
        let (sin, cos) = camera.rotation().sin_cos();
        let center = camera.center();
        let viewport = camera.viewport();
        Self {
            cos,
            sin,
            scale: camera.scale(),
            center_x: center[0],
            center_y: center[1],
            half_width: viewport[0] * 0.5,
            half_height: viewport[1] * 0.5,
        }
    }

    #[inline]
    fn project(&self, coord: Coord) -> Option<[f32; 2]> {
        if !coord.is_finite() {
            return None;
        }
        let dx = coord.x - self.center_x;
        let dy = coord.y - self.center_y;
        let sx = (dx * self.cos + dy * self.sin) * self.scale + self.half_width;
        let sy = (dx * self.sin - dy * self.cos) * self.scale + self.half_height;
        if !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        Some([sx as f32, sy as f32])
    }
}

/// 投影环并去重（相邻重复 + 闭合重复），与 [`crate::scene`] 的投影规则一致。
fn project_ring(projector: &Projector, ring: &LineString) -> Option<Vec<[f32; 2]>> {
    let mut dedup: Vec<[f32; 2]> = Vec::with_capacity(ring.coords.len());
    for &coord in &ring.coords {
        let point = projector.project(coord)?;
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

/// 把一个瓦片的几何按符号映射为屏幕像素坐标的 [`PrimitiveScene`]（不做视口裁剪，由 GPU 裁剪）。
pub fn tile_scene(
    geometry: &TileGeometry,
    camera: &Camera,
    symbol: LayerSymbol,
) -> Result<PrimitiveScene> {
    symbol.validate()?;
    let projector = Projector::new(camera);
    // 批量路径：符号只校验一次，坐标由投影函数保证有限（非法坐标整条跳过），
    // 因此用 unchecked 追加，避免逐图元重复校验；最终仍由 `PrimitiveScene::validate` 兜底。
    let mut scene = PrimitiveScene::new();
    match symbol {
        LayerSymbol::Point(point_symbol) => {
            scene.points.reserve(geometry.points.len());
            for point in &geometry.points {
                if let Some(position) = projector.project(point.coord) {
                    scene.push_point_unchecked(PointInstance {
                        color: point_symbol.color,
                        position,
                        size: point_symbol.size,
                        rotation: 0.0,
                    });
                }
            }
        }
        LayerSymbol::Line(line_symbol) => {
            let style = line_symbol.style()?;
            scene.lines.reserve(geometry.lines.len());
            for line in &geometry.lines {
                let points: Option<Vec<[f32; 2]>> =
                    line.coords.iter().map(|&c| projector.project(c)).collect();
                if let Some(points) = points
                    && points.len() >= 2
                {
                    scene.push_line_unchecked(points, style);
                }
            }
        }
        LayerSymbol::Polygon(polygon_symbol) => {
            for polygon in &geometry.polygons {
                let Some(exterior) = project_ring(&projector, &polygon.exterior) else {
                    continue;
                };
                if exterior.len() < 3 {
                    continue;
                }
                let mut holes = Vec::with_capacity(polygon.interiors.len());
                let mut ok = true;
                for ring in &polygon.interiors {
                    match project_ring(&projector, ring) {
                        Some(hole) if hole.len() >= 3 => holes.push(hole),
                        Some(_) => {}
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    scene.push_polygon(exterior, holes, polygon_symbol.fill)?;
                }
            }
        }
    }
    Ok(scene)
}

/// 单个瓦片构建的结果（几何 + 统计）。
pub type TileResult = TileData;

/// 构建一个瓦片并直接生成屏幕空间图元（供基准/调试使用；等价于 `build_tile` + `tile_scene`）。
pub fn build_tile_scene(
    root: &RootBounds,
    key: QuadKey,
    features: &[Geometry],
    simplify_tolerance: f64,
    camera: &Camera,
    symbol: LayerSymbol,
) -> Result<(PrimitiveScene, TileBuildStats)> {
    let data = build_tile(root, key, features, simplify_tolerance);
    let scene = tile_scene(&data.geometry, camera, symbol)?;
    Ok((scene, data.stats))
}

/// 瓦片级统计（`TileData` 的别名，便于按统计语义阅读）。
pub type TileStats = TileBuildStats;

/// 瓦片几何集合的内存估算（字节，用于 LRU 计费）。
pub fn geometry_bytes(geometry: &TileGeometry) -> usize {
    let lines = geometry.lines.iter().map(|line| {
        line.coords.len() * std::mem::size_of::<Coord>() + std::mem::size_of::<LineString>()
    });
    let polygons = geometry.polygons.iter().map(|polygon| {
        std::mem::size_of::<Polygon>()
            + (polygon.exterior.coords.len()
                + polygon
                    .interiors
                    .iter()
                    .map(|ring| ring.coords.len())
                    .sum::<usize>())
                * std::mem::size_of::<Coord>()
            + polygon.interiors.len() * std::mem::size_of::<LineString>()
    });
    geometry.points.len() * std::mem::size_of::<Point>()
        + lines.sum::<usize>()
        + polygons.sum::<usize>()
}

/// 按瓦片构建 GPU 图元（便捷函数：构建 → 投影 → 上传为单批次 [`CompiledScene`]）。
pub fn prepare_tile_scene(
    device: &wgpu::Device,
    root: &RootBounds,
    key: QuadKey,
    layer: &Layer,
    camera: &Camera,
    simplify_tolerance: f64,
) -> Result<CompiledScene> {
    let data = build_tile(root, key, &layer.features, simplify_tolerance);
    let scene = tile_scene(&data.geometry, camera, layer.symbol)?;
    let compiler = SceneCompiler::new();
    compiler.compile_primitive_scene(device, &scene, layer.id)
}

/// 计算特征到瓦片的映射（调试/预分区：`key` 由要素外包框中心落入的瓦片决定）。
pub fn assign_features(
    root: &RootBounds,
    level: u32,
    features: &[Geometry],
) -> HashMap<QuadKey, Vec<usize>> {
    let mut map: HashMap<QuadKey, Vec<usize>> = HashMap::new();
    for (index, feature) in features.iter().enumerate() {
        let Some(bbox) = feature.bbox() else {
            continue;
        };
        let cx = (bbox.min_x + bbox.max_x) * 0.5;
        let cy = (bbox.min_y + bbox.max_y) * 0.5;
        let key = root.key_for_point(level, cx, cy);
        map.entry(key).or_default().push(index);
    }
    map
}
