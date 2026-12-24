//! 图元 CPU 侧模型与几何构建（T0032）：点实例、线元（线段/连接/端点）、面带洞三角化。
//!
//! 坐标约定：所有图元坐标均为**目标像素坐标**（原点在左上角，x 向右、y 向下，单位物理像素）；
//! 由渲染器在顶点着色器中统一转换到 NDC。颜色为 RGBA（0..=1，非预乘），与 sRGB 目标配合时由 GPU 编码。
//!
//! 设计要点：
//! - **点**：`PointInstance` 交给实例化管线，四边形在顶点着色器按 `size + 2px` 展开，片段着色器用圆 SDF 解析 AA；
//! - **线**：CPU 只生成线段实例与连接实例（不展开宽度），线段宽度/端点/连接几何在 GPU 顶点着色器按屏幕像素展开，
//!   片段着色器用解析 SDF 做 AA；虚线参数（[`DashPattern`]）已进入实例数据作为占位，当前着色器尚未裁剪；
//! - **面**：`earcutr` 做带洞三角化；每个三角形顶点带三条边距离（仅外边界/洞边界参与 AA，内部对角线置
//!   [`FAR_EDGE_DIST`]），片段着色器取最小距离做解析 AA，避免内部对角线出现混叠缝。

use std::collections::HashSet;

use hgis_core::{HgisError, Result};

/// 内部对角线等“不参与 AA”的边的距离哨兵值（像素）。
pub const FAR_EDGE_DIST: f32 = 1.0e6;

/// 近似共线/折返判定阈值（两条相邻线段单位方向叉积的绝对值）。
pub const COLLINEAR_EPS: f32 = 1.0e-4;

/// 相邻重复点判定阈值（像素）。
pub const MIN_SEGMENT_LEN: f32 = 1.0e-3;

/// 内部折点端的端点编码：不做端边 AA（由连接几何覆盖折点区域）。
const OPEN_CAP: f32 = 3.0;

/// 校验 RGBA 颜色分量（0..=1 且有限）；供图元与场景符号共用。
pub(crate) fn validate_color(color: [f32; 4]) -> Result<()> {
    for (name, value) in ["r", "g", "b", "a"].into_iter().zip(color) {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(HgisError::InvalidInput(format!(
                "图元颜色分量 {name} 必须在 0..=1 之间且有限，实际 {value}"
            )));
        }
    }
    Ok(())
}

fn validate_position(position: [f32; 2], label: &str) -> Result<()> {
    if !position[0].is_finite() || !position[1].is_finite() {
        return Err(HgisError::InvalidInput(format!(
            "{label} 坐标必须有限，实际 ({}, {})",
            position[0], position[1]
        )));
    }
    Ok(())
}

fn validate_points(points: &[[f32; 2]], label: &str, min_len: usize) -> Result<()> {
    if points.len() < min_len {
        return Err(HgisError::InvalidInput(format!(
            "{label} 至少需要 {min_len} 个顶点，实际 {}",
            points.len()
        )));
    }
    for &point in points {
        validate_position(point, label)?;
    }
    Ok(())
}

/// 点图元实例（屏幕像素坐标、直径、旋转角与颜色）。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PointInstance {
    /// 颜色（RGBA，0..=1）。
    pub color: [f32; 4],
    /// 圆心像素坐标（左上角原点，y 向下）。
    pub position: [f32; 2],
    /// 直径（像素，必须有限且 > 0）。
    pub size: f32,
    /// 旋转弧度（对圆点视觉无影响，保留给符号/图标扩展）。
    pub rotation: f32,
}

impl PointInstance {
    /// 创建点实例并校验参数。
    pub fn new(position: [f32; 2], size: f32, color: [f32; 4]) -> Result<Self> {
        let instance = Self {
            color,
            position,
            size,
            rotation: 0.0,
        };
        instance.validate()?;
        Ok(instance)
    }

    /// 设置旋转角（弧度，必须有限）。
    pub fn with_rotation(mut self, rotation: f32) -> Result<Self> {
        self.rotation = rotation;
        self.validate()?;
        Ok(self)
    }

    /// 半径（像素）。
    pub fn radius(&self) -> f32 {
        self.size * 0.5
    }

    /// 参数校验。
    pub fn validate(&self) -> Result<()> {
        validate_position(self.position, "点图元")?;
        if !self.size.is_finite() || self.size <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "点图元直径必须有限且 > 0，实际 {}",
                self.size
            )));
        }
        if !self.rotation.is_finite() {
            return Err(HgisError::InvalidInput(format!(
                "点图元旋转角必须有限，实际 {}",
                self.rotation
            )));
        }
        validate_color(self.color)
    }
}

/// 折线连接样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    /// 尖角连接（超过 `miter_limit` 时退化为斜切）。
    #[default]
    Miter,
    /// 斜切连接。
    Bevel,
    /// 圆角连接（由圆形实例填充）。
    Round,
}

/// 折线端点样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    /// 平头（在端点处截断）。
    #[default]
    Butt,
    /// 圆头（以半宽为半径的半圆）。
    Round,
    /// 方头（沿方向延伸半宽）。
    Square,
}

/// 虚线参数占位（`dash`/`gap`/`offset` 均以像素为单位）。
///
/// T0032 仅将参数写入线段实例并传入着色器，尚未做虚线裁剪；后续任务在片段着色器中按沿线距离裁剪。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DashPattern {
    /// 实线段长度（像素，> 0）。
    pub dash: f32,
    /// 间隔长度（像素，> 0）。
    pub gap: f32,
    /// 起始偏移（像素，有限）。
    pub offset: f32,
}

impl DashPattern {
    /// 创建虚线参数并校验。
    pub fn new(dash: f32, gap: f32) -> Result<Self> {
        let pattern = Self {
            dash,
            gap,
            offset: 0.0,
        };
        pattern.validate()?;
        Ok(pattern)
    }

    /// 设置起始偏移。
    pub fn with_offset(mut self, offset: f32) -> Result<Self> {
        self.offset = offset;
        self.validate()?;
        Ok(self)
    }

    fn validate(&self) -> Result<()> {
        if !self.dash.is_finite() || self.dash <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "虚线实段长度必须有限且 > 0，实际 {}",
                self.dash
            )));
        }
        if !self.gap.is_finite() || self.gap <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "虚线间隔长度必须有限且 > 0，实际 {}",
                self.gap
            )));
        }
        if !self.offset.is_finite() {
            return Err(HgisError::InvalidInput(format!(
                "虚线偏移必须有限，实际 {}",
                self.offset
            )));
        }
        Ok(())
    }
}

/// 线样式：线宽、颜色、连接/端点样式、miter 限制与虚线占位。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineStyle {
    /// 线宽（像素，> 0）。
    pub width: f32,
    /// 颜色（RGBA，0..=1）。
    pub color: [f32; 4],
    /// 连接样式。
    pub join: LineJoin,
    /// 端点样式。
    pub cap: LineCap,
    /// miter 限制倍数（≥ 1.0；默认 4.0）。
    pub miter_limit: f32,
    /// 虚线参数占位（`None` 为实线）。
    pub dash: Option<DashPattern>,
}

impl Default for LineStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            color: [0.0, 0.0, 0.0, 1.0],
            join: LineJoin::Miter,
            cap: LineCap::Butt,
            miter_limit: 4.0,
            dash: None,
        }
    }
}

impl LineStyle {
    /// 以线宽与颜色创建样式（默认 Miter/Butt/miter_limit=4）。
    pub fn new(width: f32, color: [f32; 4]) -> Result<Self> {
        let style = Self {
            width,
            color,
            ..Self::default()
        };
        style.validate()?;
        Ok(style)
    }

    /// 设置连接样式。
    pub fn with_join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    /// 设置端点样式。
    pub fn with_cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    /// 设置 miter 限制倍数（调用方保证 ≥ 1.0，否则 [`Self::validate`] 报错）。
    pub fn with_miter_limit(mut self, miter_limit: f32) -> Self {
        self.miter_limit = miter_limit;
        self
    }

    /// 设置虚线占位参数。
    pub fn with_dash(mut self, dash: Option<DashPattern>) -> Self {
        self.dash = dash;
        self
    }

    /// 半宽（像素）。
    pub fn half_width(&self) -> f32 {
        self.width * 0.5
    }

    /// 样式校验。
    pub fn validate(&self) -> Result<()> {
        if !self.width.is_finite() || self.width <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "线宽必须有限且 > 0，实际 {}",
                self.width
            )));
        }
        validate_color(self.color)?;
        if !self.miter_limit.is_finite() || self.miter_limit < 1.0 {
            return Err(HgisError::InvalidInput(format!(
                "miter 限制必须有限且 ≥ 1.0，实际 {}",
                self.miter_limit
            )));
        }
        if let Some(dash) = &self.dash {
            dash.validate()?;
        }
        Ok(())
    }
}

/// 一条折线（像素坐标点序列 + 样式）。
#[derive(Debug, Clone, PartialEq)]
pub struct LineStrip {
    /// 折线顶点（像素坐标，至少 2 个点；相邻重复点在构建时被忽略）。
    pub points: Vec<[f32; 2]>,
    /// 线样式。
    pub style: LineStyle,
}

impl LineStrip {
    /// 创建折线并校验（坐标有限、样式合法；顶点数可少于 2，构建几何时忽略）。
    pub fn new(points: Vec<[f32; 2]>, style: LineStyle) -> Result<Self> {
        for &point in &points {
            validate_position(point, "折线")?;
        }
        style.validate()?;
        Ok(Self { points, style })
    }

    /// 顶点数。
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// 是否没有顶点。
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// 面要素（外环 + 若干洞 + 颜色）。
#[derive(Debug, Clone, PartialEq)]
pub struct PolygonShape {
    /// 外环顶点（像素坐标，至少 3 个，首尾不要求重复）。
    pub exterior: Vec<[f32; 2]>,
    /// 洞（每个至少 3 个顶点）。
    pub holes: Vec<Vec<[f32; 2]>>,
    /// 填充颜色（RGBA，0..=1）。
    pub color: [f32; 4],
}

impl PolygonShape {
    /// 创建面带洞并校验。
    pub fn new(
        exterior: Vec<[f32; 2]>,
        holes: Vec<Vec<[f32; 2]>>,
        color: [f32; 4],
    ) -> Result<Self> {
        validate_points(&exterior, "面外环", 3)?;
        for (index, hole) in holes.iter().enumerate() {
            validate_points(hole, &format!("面第 {index} 个洞"), 3)?;
        }
        validate_color(color)?;
        Ok(Self {
            exterior,
            holes,
            color,
        })
    }

    /// 创建无洞面。
    pub fn simple(exterior: Vec<[f32; 2]>, color: [f32; 4]) -> Result<Self> {
        Self::new(exterior, Vec::new(), color)
    }

    fn validate(&self) -> Result<()> {
        validate_points(&self.exterior, "面外环", 3)?;
        for (index, hole) in self.holes.iter().enumerate() {
            validate_points(hole, &format!("面第 {index} 个洞"), 3)?;
        }
        validate_color(self.color)
    }
}

/// 待渲染图元集合（一次提交的全部点、线、面）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrimitiveScene {
    /// 点实例。
    pub points: Vec<PointInstance>,
    /// 折线。
    pub lines: Vec<LineStrip>,
    /// 面带洞。
    pub polygons: Vec<PolygonShape>,
}

impl PrimitiveScene {
    /// 创建空场景。
    pub fn new() -> Self {
        Self::default()
    }

    /// 是否不含任何图元。
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.lines.is_empty() && self.polygons.is_empty()
    }

    /// 追加一个点实例。
    pub fn push_point(&mut self, point: PointInstance) -> Result<()> {
        point.validate()?;
        self.points.push(point);
        Ok(())
    }

    /// 追加一条折线。
    pub fn push_line(&mut self, points: Vec<[f32; 2]>, style: LineStyle) -> Result<()> {
        self.lines.push(LineStrip::new(points, style)?);
        Ok(())
    }

    /// 追加一个面带洞。
    pub fn push_polygon(
        &mut self,
        exterior: Vec<[f32; 2]>,
        holes: Vec<Vec<[f32; 2]>>,
        color: [f32; 4],
    ) -> Result<()> {
        self.polygons
            .push(PolygonShape::new(exterior, holes, color)?);
        Ok(())
    }

    /// 校验场景内全部图元。
    pub fn validate(&self) -> Result<()> {
        for point in &self.points {
            point.validate()?;
        }
        for line in &self.lines {
            for &point in &line.points {
                validate_position(point, "折线")?;
            }
            line.style.validate()?;
        }
        for polygon in &self.polygons {
            polygon.validate()?;
        }
        Ok(())
    }
}

/// 面三角化结果（顶点为输入外环 + 各洞的顺序拼接，`indices` 每 3 个为逆时针/顺时针一致的三角形）。
#[derive(Debug, Clone, PartialEq)]
pub struct PolygonMesh {
    /// 拼接后的顶点（外环在前，随后各洞）。
    pub vertices: Vec<[f32; 2]>,
    /// 三角形索引（每 3 个一组，指向 `vertices`）。
    pub indices: Vec<u32>,
}

impl PolygonMesh {
    /// 三角形数量。
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// 按索引遍历三角形顶点坐标。
    pub fn triangles(&self) -> impl Iterator<Item = [[f32; 2]; 3]> + '_ {
        self.indices.chunks_exact(3).map(|tri| {
            [
                self.vertices[tri[0] as usize],
                self.vertices[tri[1] as usize],
                self.vertices[tri[2] as usize],
            ]
        })
    }

    /// 三角化总面积（像素²，绝对值之和）。
    pub fn area(&self) -> f64 {
        self.triangles()
            .map(|[a, b, c]| {
                let ab = (
                    f64::from(b[0]) - f64::from(a[0]),
                    f64::from(b[1]) - f64::from(a[1]),
                );
                let ac = (
                    f64::from(c[0]) - f64::from(a[0]),
                    f64::from(c[1]) - f64::from(a[1]),
                );
                0.5 * (ab.0 * ac.1 - ab.1 * ac.0).abs()
            })
            .sum()
    }
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a <= b { (a, b) } else { (b, a) }
}

/// 使用 `earcutr` 对外环 + 洞做三角化（像素坐标）。
///
/// - 输入顶点数不足、坐标非有限或三角化失败返回 [`HgisError::InvalidInput`]；
/// - 面积为 0 的退化三角形（共线/重复点）会被过滤；全退化多边形返回空 `indices`（合法但无填充）。
pub fn triangulate_polygon(exterior: &[[f32; 2]], holes: &[Vec<[f32; 2]>]) -> Result<PolygonMesh> {
    validate_points(exterior, "面外环", 3)?;
    for (index, hole) in holes.iter().enumerate() {
        validate_points(hole, &format!("面第 {index} 个洞"), 3)?;
    }

    let mut vertices: Vec<[f32; 2]> =
        Vec::with_capacity(exterior.len() + holes.iter().map(Vec::len).sum::<usize>());
    let mut flat: Vec<f64> = Vec::with_capacity(vertices.capacity() * 2);
    let mut hole_starts: Vec<usize> = Vec::with_capacity(holes.len());

    for &point in exterior {
        vertices.push(point);
        flat.push(f64::from(point[0]));
        flat.push(f64::from(point[1]));
    }
    for hole in holes {
        hole_starts.push(vertices.len());
        for &point in hole {
            vertices.push(point);
            flat.push(f64::from(point[0]));
            flat.push(f64::from(point[1]));
        }
    }

    let raw = earcutr::earcut(&flat, &hole_starts, 2)
        .map_err(|err| HgisError::InvalidInput(format!("多边形三角化失败（earcut）: {err}")))?;

    let vertex_count = vertices.len();
    let mut indices = Vec::with_capacity(raw.len());
    for tri in raw.chunks_exact(3) {
        let (a, b, c) = (tri[0], tri[1], tri[2]);
        if a >= vertex_count || b >= vertex_count || c >= vertex_count {
            return Err(HgisError::Internal(format!(
                "earcut 返回越界索引 ({a}, {b}, {c})，顶点数 {vertex_count}"
            )));
        }
        let pa = vertices[a];
        let pb = vertices[b];
        let pc = vertices[c];
        let cross = (f64::from(pb[0]) - f64::from(pa[0])) * (f64::from(pc[1]) - f64::from(pa[1]))
            - (f64::from(pb[1]) - f64::from(pa[1])) * (f64::from(pc[0]) - f64::from(pa[0]));
        if cross.abs() > 1.0e-9 {
            indices.extend_from_slice(&[a as u32, b as u32, c as u32]);
        }
    }

    Ok(PolygonMesh { vertices, indices })
}

/// 面三角形顶点（GPU 顶点布局，48 字节）：颜色、位置与三条边的带符号距离（正数在三角形内部）。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PolygonVertex {
    /// 颜色（RGBA）。
    pub color: [f32; 4],
    /// 像素坐标。
    pub position: [f32; 2],
    /// 对齐填充。
    pub _pad: [f32; 2],
    /// 到三条边的带符号距离（像素，正数在内）；内部对角线为 [`FAR_EDGE_DIST`]。
    pub edge_dist: [f32; 3],
    /// 对齐填充。
    pub _pad2: f32,
}

/// 收集外环与所有洞的边界边（按顶点索引，无向）。
fn boundary_edge_set(exterior: &[[f32; 2]], holes: &[Vec<[f32; 2]>]) -> HashSet<(u32, u32)> {
    let mut edges = HashSet::new();
    let mut collect = |ring: &[[f32; 2]], offset: u32| {
        let len = ring.len() as u32;
        for i in 0..len {
            let next = (i + 1) % len;
            edges.insert(edge_key(offset + i, offset + next));
        }
    };
    collect(exterior, 0);
    let mut offset = exterior.len() as u32;
    for hole in holes {
        collect(hole, offset);
        offset += hole.len() as u32;
    }
    edges
}

fn distance_to_line(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let ex = b[0] - a[0];
    let ey = b[1] - a[1];
    let len = (ex * ex + ey * ey).sqrt();
    if len <= f32::EPSILON {
        return 0.0;
    }
    ((ex * (p[1] - a[1]) - ey * (p[0] - a[0])) / len).abs()
}

/// 把面带洞展开为带解析 AA 属性的三角形顶点列表（每 3 个顶点一个三角形，无需索引缓冲）。
///
/// 每条三角形边若属于输入外环或洞的边界，则参与 AA（边上顶点距离 0、对角顶点距离为高）；
/// 若为三角化产生的内部对角线，则整条边距离置为 [`FAR_EDGE_DIST`]，避免相邻三角形在内部对角线处
/// 各贡献 50% 覆盖而产生可见细缝。
pub fn polygon_vertices(shape: &PolygonShape) -> Result<Vec<PolygonVertex>> {
    shape.validate()?;
    let mesh = triangulate_polygon(&shape.exterior, &shape.holes)?;
    let boundary = boundary_edge_set(&shape.exterior, &shape.holes);
    let mut out = Vec::with_capacity(mesh.indices.len());
    for tri in mesh.indices.chunks_exact(3) {
        let (ia, ib, ic) = (tri[0], tri[1], tri[2]);
        let pa = mesh.vertices[ia as usize];
        let pb = mesh.vertices[ib as usize];
        let pc = mesh.vertices[ic as usize];
        let h_a = distance_to_line(pa, pb, pc);
        let h_b = distance_to_line(pb, pc, pa);
        let h_c = distance_to_line(pc, pa, pb);
        let e_bc = boundary.contains(&edge_key(ib, ic));
        let e_ca = boundary.contains(&edge_key(ic, ia));
        let e_ab = boundary.contains(&edge_key(ia, ib));
        let pick = |is_boundary: bool, value: f32| if is_boundary { value } else { FAR_EDGE_DIST };
        let attrs = [
            [pick(e_bc, h_a), pick(e_ca, 0.0), pick(e_ab, 0.0)],
            [pick(e_bc, 0.0), pick(e_ca, h_b), pick(e_ab, 0.0)],
            [pick(e_bc, 0.0), pick(e_ca, 0.0), pick(e_ab, h_c)],
        ];
        for (position, edge_dist) in [(pa, attrs[0]), (pb, attrs[1]), (pc, attrs[2])] {
            out.push(PolygonVertex {
                color: shape.color,
                position,
                _pad: [0.0; 2],
                edge_dist,
                _pad2: 0.0,
            });
        }
    }
    Ok(out)
}

/// 线段实例（GPU 布局，64 字节）：着色器按屏幕像素展开宽度、端点与解析 AA。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SegmentInstance {
    /// 颜色（RGBA）。
    pub color: [f32; 4],
    /// 起点（像素坐标）。
    pub p0: [f32; 2],
    /// 终点（像素坐标）。
    pub p1: [f32; 2],
    /// 半宽（像素）。
    pub half_width: f32,
    /// 起点端点样式编码：0=Butt、1=Round、2=Square、3=Open（内部折点端，不做端边 AA）。
    pub cap_start: f32,
    /// 终点端点样式编码：0=Butt、1=Round、2=Square、3=Open（内部折点端，不做端边 AA）。
    pub cap_end: f32,
    /// 对齐填充。
    pub _pad: f32,
    /// 虚线占位：`[dash, gap, offset, 0]`，全 0 表示实线。
    pub dash: [f32; 4],
}

/// 连接实例（GPU 布局，64 字节）：顶点着色器根据 `prev/curr/next` 计算斜切/尖角连接三角形。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct JoinInstance {
    /// 颜色（RGBA）。
    pub color: [f32; 4],
    /// 前一顶点（像素坐标）。
    pub prev: [f32; 2],
    /// 当前顶点（像素坐标）。
    pub curr: [f32; 2],
    /// 下一顶点（像素坐标）。
    pub next: [f32; 2],
    /// 对齐填充。
    pub _pad: [f32; 2],
    /// `[half_width, miter_limit, kind, 0]`，`kind`：0=Bevel、1=Miter。
    pub params: [f32; 4],
}

/// 线几何构建结果（尚未上传 GPU）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LineGeometry {
    /// 线段实例（每条非零长度线段一个）。
    pub segments: Vec<SegmentInstance>,
    /// 斜切/尖角连接实例（Miter/Bevel 折点）。
    pub joins: Vec<JoinInstance>,
    /// 圆角连接（复用圆点管线绘制）。
    pub round_joins: Vec<PointInstance>,
}

impl LineGeometry {
    /// 是否没有任何线几何。
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.joins.is_empty() && self.round_joins.is_empty()
    }
}

fn cap_code(cap: LineCap) -> f32 {
    match cap {
        LineCap::Butt => 0.0,
        LineCap::Round => 1.0,
        LineCap::Square => 2.0,
    }
}

fn dedup_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for &point in points {
        if let Some(last) = out.last() {
            let dx = point[0] - last[0];
            let dy = point[1] - last[1];
            if (dx * dx + dy * dy).sqrt() < MIN_SEGMENT_LEN {
                continue;
            }
        }
        out.push(point);
    }
    out
}

/// 把一条折线追加到 `geometry`（不做 GPU 上传）。
///
/// 规则：相邻重复点被忽略；<2 个有效顶点不产生几何；内部折点若接近共线或 180° 折返则不加连接实例；
/// 圆角连接生成一个直径等于线宽的圆点实例；Miter/Bevel 生成连接实例（miter 超限由着色器退化为 Bevel）；
/// 虚线参数写入每条线段实例的 `dash` 字段作为占位。
pub fn append_line(geometry: &mut LineGeometry, strip: &LineStrip) -> Result<()> {
    strip.style.validate()?;
    for &point in &strip.points {
        validate_position(point, "折线")?;
    }
    let points = dedup_points(&strip.points);
    if points.len() < 2 {
        return Ok(());
    }

    let style = strip.style;
    let half_width = style.half_width();
    let dash = style
        .dash
        .map(|d| [d.dash, d.gap, d.offset, 0.0])
        .unwrap_or([0.0; 4]);
    let cap = cap_code(style.cap);

    for (index, pair) in points.windows(2).enumerate() {
        let is_first = index == 0;
        let is_last = index + 2 == points.len();
        geometry.segments.push(SegmentInstance {
            color: style.color,
            p0: pair[0],
            p1: pair[1],
            half_width,
            cap_start: if is_first { cap } else { OPEN_CAP },
            cap_end: if is_last { cap } else { OPEN_CAP },
            _pad: 0.0,
            dash,
        });
    }

    for index in 1..points.len() - 1 {
        let prev = points[index - 1];
        let curr = points[index];
        let next = points[index + 1];
        let d0 = [curr[0] - prev[0], curr[1] - prev[1]];
        let d1 = [next[0] - curr[0], next[1] - curr[1]];
        let len0 = (d0[0] * d0[0] + d0[1] * d0[1]).sqrt();
        let len1 = (d1[0] * d1[0] + d1[1] * d1[1]).sqrt();
        if len0 <= f32::EPSILON || len1 <= f32::EPSILON {
            continue;
        }
        let sin = (d0[0] * d1[1] - d0[1] * d1[0]) / (len0 * len1);
        if sin.abs() < COLLINEAR_EPS {
            continue;
        }
        match style.join {
            LineJoin::Round => {
                geometry.round_joins.push(PointInstance {
                    color: style.color,
                    position: curr,
                    size: style.width,
                    rotation: 0.0,
                });
            }
            LineJoin::Bevel | LineJoin::Miter => {
                let kind = if style.join == LineJoin::Miter {
                    1.0
                } else {
                    0.0
                };
                geometry.joins.push(JoinInstance {
                    color: style.color,
                    prev,
                    curr,
                    next,
                    _pad: [0.0; 2],
                    params: [half_width, style.miter_limit, kind, 0.0],
                });
            }
        }
    }

    Ok(())
}

/// 构建一组折线的线几何（顺序与输入一致）。
pub fn build_line_geometry(strips: &[LineStrip]) -> Result<LineGeometry> {
    let mut geometry = LineGeometry::default();
    for strip in strips {
        append_line(&mut geometry, strip)?;
    }
    Ok(geometry)
}
