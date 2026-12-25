//! wgpu 图元渲染器（T0032）：管线创建、GPU 缓冲准备与绘制。
//!
//! 四个管线共享同一视口 uniform（绑定组 0）与同一份 WGSL 着色器：
//! - `points`：实例化圆点（6 顶点 × N 实例，顶点着色器展开四边形，片段圆 SDF 解析 AA）；
//! - `segments`：实例化线段（顶点着色器按屏幕像素扩展宽度/端点，片段盒/胶囊 SDF 解析 AA）；
//! - `joins`：实例化连接（顶点着色器按 prev/curr/next 计算 Bevel/Miter 几何，片段仅外侧边 AA）；
//! - `polygons`：非索引三角形（earcut 结果，顶点携带边界距离属性，片段解析 AA）。
//!
//! 绘制顺序：面 → 圆角连接 → 斜切/尖角连接 → 线段 → 点（后绘制的图元覆盖先绘制的图元）。

use std::borrow::Cow;

use hgis_core::Result;
use wgpu::util::DeviceExt;

use super::geometry::{
    JoinInstance, LineGeometry, PointInstance, PolygonVertex, PrimitiveScene, SegmentInstance,
    build_line_geometry, polygon_vertices,
};
use crate::scene::CompiledScene;

const SHADERS: &str = include_str!("shaders.wgsl");

const VIEWPORT_BYTES: u64 = 16;

// 注意：`vertex_attr_array!` 按格式大小累加偏移、不做结构体对齐填充；本模块结构体含对齐字段，
// 因此显式写出偏移，并用下方 `offset_of!` 断言与 Rust 结构体布局保持一致。
const fn attr(
    format: wgpu::VertexFormat,
    offset: u64,
    shader_location: u32,
) -> wgpu::VertexAttribute {
    wgpu::VertexAttribute {
        format,
        offset,
        shader_location,
    }
}

const POINT_ATTRS: [wgpu::VertexAttribute; 4] = [
    attr(wgpu::VertexFormat::Float32x4, 0, 0),
    attr(wgpu::VertexFormat::Float32x2, 16, 1),
    attr(wgpu::VertexFormat::Float32, 24, 2),
    attr(wgpu::VertexFormat::Float32, 28, 3),
];

const SEGMENT_ATTRS: [wgpu::VertexAttribute; 6] = [
    attr(wgpu::VertexFormat::Float32x4, 0, 0),
    attr(wgpu::VertexFormat::Float32x2, 16, 1),
    attr(wgpu::VertexFormat::Float32x2, 24, 2),
    attr(wgpu::VertexFormat::Float32, 32, 3),
    attr(wgpu::VertexFormat::Float32x2, 36, 4),
    attr(wgpu::VertexFormat::Float32x4, 48, 5),
];

const JOIN_ATTRS: [wgpu::VertexAttribute; 5] = [
    attr(wgpu::VertexFormat::Float32x4, 0, 0),
    attr(wgpu::VertexFormat::Float32x2, 16, 1),
    attr(wgpu::VertexFormat::Float32x2, 24, 2),
    attr(wgpu::VertexFormat::Float32x2, 32, 3),
    attr(wgpu::VertexFormat::Float32x4, 48, 4),
];

const POLYGON_ATTRS: [wgpu::VertexAttribute; 3] = [
    attr(wgpu::VertexFormat::Float32x4, 0, 0),
    attr(wgpu::VertexFormat::Float32x2, 16, 1),
    attr(wgpu::VertexFormat::Float32x3, 32, 2),
];

// 顶点布局与 Rust 结构体字段偏移的编译期一致性检查
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<PointInstance>() == 32);
    assert!(offset_of!(PointInstance, color) == 0);
    assert!(offset_of!(PointInstance, position) == 16);
    assert!(offset_of!(PointInstance, size) == 24);
    assert!(offset_of!(PointInstance, rotation) == 28);

    assert!(size_of::<SegmentInstance>() == 64);
    assert!(offset_of!(SegmentInstance, color) == 0);
    assert!(offset_of!(SegmentInstance, p0) == 16);
    assert!(offset_of!(SegmentInstance, p1) == 24);
    assert!(offset_of!(SegmentInstance, half_width) == 32);
    assert!(offset_of!(SegmentInstance, cap_start) == 36);
    assert!(offset_of!(SegmentInstance, cap_end) == 40);
    assert!(offset_of!(SegmentInstance, dash) == 48);

    assert!(size_of::<JoinInstance>() == 64);
    assert!(offset_of!(JoinInstance, color) == 0);
    assert!(offset_of!(JoinInstance, prev) == 16);
    assert!(offset_of!(JoinInstance, curr) == 24);
    assert!(offset_of!(JoinInstance, next) == 32);
    assert!(offset_of!(JoinInstance, params) == 48);

    assert!(size_of::<PolygonVertex>() == 48);
    assert!(offset_of!(PolygonVertex, color) == 0);
    assert!(offset_of!(PolygonVertex, position) == 16);
    assert!(offset_of!(PolygonVertex, edge_dist) == 32);
};

fn point_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<PointInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &POINT_ATTRS,
    }
}

fn segment_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SegmentInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &SEGMENT_ATTRS,
    }
}

fn join_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<JoinInstance>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &JOIN_ATTRS,
    }
}

fn polygon_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<PolygonVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &POLYGON_ATTRS,
    }
}

struct Pipelines {
    points: wgpu::RenderPipeline,
    segments: wgpu::RenderPipeline,
    joins: wgpu::RenderPipeline,
    polygons: wgpu::RenderPipeline,
}

/// 图元渲染器：持有管线、视口 uniform 与绑定组；可重复用于不同目标纹理。
pub struct PrimitiveRenderer {
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    viewport_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    pipelines: Pipelines,
}

impl std::fmt::Debug for PrimitiveRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrimitiveRenderer")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl PrimitiveRenderer {
    /// 创建渲染器（编译四个管线）。`format` 为渲染目标纹理格式（如表面格式或 `Rgba8Unorm`）。
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hgis.primitives.shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADERS)),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hgis.primitives.viewport.layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hgis.primitives.layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let viewport_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.primitives.viewport"),
            size: VIEWPORT_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hgis.primitives.viewport.bind-group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: viewport_buffer.as_entire_binding(),
            }],
        });

        let create_pipeline =
            |label: &str,
             vs_entry: &str,
             fs_entry: &str,
             buffers: &[wgpu::VertexBufferLayout<'static>]| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some(vs_entry),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers,
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        strip_index_format: None,
                        front_face: wgpu::FrontFace::Ccw,
                        cull_mode: None,
                        unclipped_depth: false,
                        polygon_mode: wgpu::PolygonMode::Fill,
                        conservative: false,
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some(fs_entry),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview: None,
                    cache: None,
                })
            };

        let pipelines = Pipelines {
            points: create_pipeline(
                "hgis.primitives.points",
                "vs_point",
                "fs_point",
                &[point_buffer_layout()],
            ),
            segments: create_pipeline(
                "hgis.primitives.segments",
                "vs_segment",
                "fs_segment",
                &[segment_buffer_layout()],
            ),
            joins: create_pipeline(
                "hgis.primitives.joins",
                "vs_join",
                "fs_join",
                &[join_buffer_layout()],
            ),
            polygons: create_pipeline(
                "hgis.primitives.polygons",
                "vs_polygon",
                "fs_polygon",
                &[polygon_buffer_layout()],
            ),
        };

        Self {
            queue: queue.clone(),
            format,
            viewport_buffer,
            bind_group,
            pipelines,
        }
    }

    /// 渲染目标格式。
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// 在已准备的图元批次上编码一次渲染（可选清屏；`viewport` 为目标像素尺寸，0 按 1 处理）。
    ///
    /// `encoder` 与 `prepared` 的借用生命周期覆盖整个 `RenderPass`。
    pub fn render<'a>(
        &'a self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &'a wgpu::TextureView,
        viewport: (u32, u32),
        clear: Option<wgpu::Color>,
        prepared: &'a PreparedPrimitives,
    ) {
        self.write_viewport(viewport);
        let mut pass = self.begin_pass(encoder, target, clear);
        prepared.draw(&mut pass, self);
    }

    /// 编码一次编译场景渲染：写入一次视口 uniform，按批次顺序绘制（可选清屏）。
    ///
    /// 与 [`Self::render`] 的区别是绘制对象为 [`CompiledScene`]（可能含多个批次），
    /// 视口 uniform 只写一次；批次顺序即图层叠加顺序。
    pub fn render_compiled<'a>(
        &'a self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &'a wgpu::TextureView,
        viewport: (u32, u32),
        clear: Option<wgpu::Color>,
        scene: &'a CompiledScene,
    ) {
        self.write_viewport(viewport);
        let mut pass = self.begin_pass(encoder, target, clear);
        scene.draw(&mut pass, self);
    }

    fn write_viewport(&self, viewport: (u32, u32)) {
        let width = viewport.0.max(1) as f32;
        let height = viewport.1.max(1) as f32;
        self.queue.write_buffer(
            &self.viewport_buffer,
            0,
            bytemuck::cast_slice(&[width, height, 0.0, 0.0]),
        );
    }

    fn begin_pass<'a>(
        &'a self,
        encoder: &'a mut wgpu::CommandEncoder,
        target: &'a wgpu::TextureView,
        clear: Option<wgpu::Color>,
    ) -> wgpu::RenderPass<'a> {
        let load = match clear {
            Some(color) => wgpu::LoadOp::Clear(color),
            None => wgpu::LoadOp::Load,
        };
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hgis.primitives.pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        })
    }

    /// 便捷方法：校验场景、准备 GPU 缓冲并编码一次渲染。
    pub fn render_scene(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        viewport: (u32, u32),
        clear: Option<wgpu::Color>,
        scene: &PrimitiveScene,
    ) -> Result<()> {
        let prepared = PreparedPrimitives::prepare(device, scene)?;
        self.render(encoder, target, viewport, clear, &prepared);
        Ok(())
    }
}

/// 每个实例类别使用的 GPU 缓冲数：环形复用最近 N 帧的缓冲，避免每帧销毁/重建大缓冲。
///
/// wgpu 队列最多保留 2 帧在途；3 个槽位足以保证「本帧写入的缓冲不会覆盖仍在途帧的缓冲」。
const RING_SLOTS: usize = 3;

/// 按实例类别维护的 GPU 顶点缓冲环形池（跨帧复用）。
///
/// 缓冲按 `VERTEX | COPY_DST` 创建并按 2 倍扩容；数据通过 `queue.write_buffer`（`begin_frame` 之后）
/// 或 `create_buffer_init`（未开始帧）写入。`queue.write_buffer` 在 wgpu 内部走映射暂存缓冲再拷入
/// 顶点缓冲，无需同步等待映射回调，是逐帧路径的默认方式。
#[derive(Debug)]
pub struct GpuBuffers {
    pools: [BufferPool; 5],
    next: usize,
}

impl Default for GpuBuffers {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuBuffers {
    /// 新建空缓冲池。
    pub fn new() -> Self {
        Self {
            pools: std::array::from_fn(|_| BufferPool::default()),
            next: 0,
        }
    }

    /// 开始一帧：切换到下一个环形槽位。
    pub fn begin_frame(&mut self) {
        self.next = (self.next + 1) % RING_SLOTS;
    }

    /// 结束一帧：推进环形槽位（与 `begin_frame` 成对调用；无需额外提交）。
    pub fn end_frame(&mut self) {
        self.next = (self.next + 1) % RING_SLOTS;
    }

    /// 把 `data` 写入当前槽位的 `category` 缓冲，返回 (缓冲, 元素数)；空数据返回 `None`。
    fn upload<T: bytemuck::Pod>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        category: usize,
        label: &str,
        data: &[T],
    ) -> Option<(wgpu::Buffer, u32)> {
        if data.is_empty() {
            return None;
        }
        let bytes: &[u8] = bytemuck::cast_slice(data);
        let pool = &mut self.pools[category];
        let buffer = pool.buffer(device, self.next, label, bytes.len());
        queue.write_buffer(buffer, 0, bytes);
        Some((buffer.clone(), data.len() as u32))
    }
}

#[derive(Debug, Default)]
struct BufferPool {
    slots: [Option<wgpu::Buffer>; RING_SLOTS],
    capacities: [u64; RING_SLOTS],
}

impl BufferPool {
    fn buffer(
        &mut self,
        device: &wgpu::Device,
        slot: usize,
        label: &str,
        needed: usize,
    ) -> &wgpu::Buffer {
        let needed = needed as u64;
        if self.capacities[slot] < needed {
            // 2 倍扩容（至少满足本次写入），减少逐帧增长时的重建次数。
            let capacity = (self.capacities[slot] * 2).max(needed);
            self.slots[slot] = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.capacities[slot] = capacity;
        }
        self.slots[slot].as_ref().expect("缓冲已分配")
    }
}

/// 上传一个实例类别：有 `queue` 走环形缓冲复用，否则退化为一次性缓冲。
fn upload_category<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: Option<&wgpu::Queue>,
    buffers: &mut GpuBuffers,
    category: usize,
    label: &str,
    data: &[T],
) -> (Option<wgpu::Buffer>, u32) {
    if data.is_empty() {
        return (None, 0);
    }
    match queue {
        Some(queue) => match buffers.upload(device, queue, category, label, data) {
            Some((buffer, count)) => (Some(buffer), count),
            None => (None, 0),
        },
        None => {
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::cast_slice(data),
                usage: wgpu::BufferUsages::VERTEX,
            });
            (Some(buffer), data.len() as u32)
        }
    }
}

/// 已上传 GPU 的图元批次（按管线分组）。可在多个帧/多个渲染通道中复用。
#[derive(Debug)]
pub struct PreparedPrimitives {
    polygons: Option<wgpu::Buffer>,
    polygon_vertex_count: u32,
    round_joins: Option<wgpu::Buffer>,
    round_join_count: u32,
    joins: Option<wgpu::Buffer>,
    join_count: u32,
    segments: Option<wgpu::Buffer>,
    segment_count: u32,
    points: Option<wgpu::Buffer>,
    point_count: u32,
}

impl PreparedPrimitives {
    /// 校验场景并把全部图元构建为 GPU 顶点/实例缓冲。
    ///
    /// 无图元的类别不创建缓冲；空场景得到空批次（[`Self::is_empty`] 为 true）。
    /// 每次调用创建独立缓冲，适合一次性/低频批次；逐帧路径请使用 [`Self::prepare_with_buffers`]
    /// 复用跨帧环形缓冲。
    pub fn prepare(device: &wgpu::Device, scene: &PrimitiveScene) -> Result<Self> {
        let mut buffers = GpuBuffers::new();
        Self::prepare_with_buffers(device, None, &mut buffers, scene)
    }

    /// 校验场景并把全部图元构建为 GPU 顶点/实例缓冲，优先复用 `buffers` 中的环形缓冲。
    ///
    /// 未提供 `queue` 时退化为一次性缓冲（`create_buffer_init` 语义等价）；提供 `queue` 时
    /// 数据通过 `queue.write_buffer` 写入复用缓冲，并在结束时推进环形槽位。
    pub fn prepare_with_buffers(
        device: &wgpu::Device,
        queue: Option<&wgpu::Queue>,
        buffers: &mut GpuBuffers,
        scene: &PrimitiveScene,
    ) -> Result<Self> {
        scene.validate()?;
        Self::prepare_validated_with_buffers(device, queue, buffers, scene)
    }

    /// 同 [`Self::prepare_with_buffers`]，但**跳过 `scene.validate()`**。
    ///
    /// 供已保证图元合法的内部批量路径使用（如 LOD 瓦片投影：坐标由投影函数过滤、符号在构建时
    /// 校验、面三角化失败仍会返回错误）；调用方必须确保 `scene` 合法，否则可能上传非法缓冲。
    pub(crate) fn prepare_validated_with_buffers(
        device: &wgpu::Device,
        queue: Option<&wgpu::Queue>,
        buffers: &mut GpuBuffers,
        scene: &PrimitiveScene,
    ) -> Result<Self> {
        let mut polygon_data: Vec<PolygonVertex> = Vec::new();
        for shape in &scene.polygons {
            polygon_data.extend(polygon_vertices(shape)?);
        }

        let LineGeometry {
            segments,
            joins,
            round_joins,
        } = build_line_geometry(&scene.lines)?;

        let (polygons, polygon_vertex_count) = upload_category(
            device,
            queue,
            buffers,
            0,
            "hgis.primitives.polygons",
            &polygon_data,
        );
        let (round_joins, round_join_count) = upload_category(
            device,
            queue,
            buffers,
            1,
            "hgis.primitives.round-joins",
            &round_joins,
        );
        let (joins, join_count) =
            upload_category(device, queue, buffers, 2, "hgis.primitives.joins", &joins);
        let (segments, segment_count) = upload_category(
            device,
            queue,
            buffers,
            3,
            "hgis.primitives.segments",
            &segments,
        );
        let (points, point_count) = upload_category(
            device,
            queue,
            buffers,
            4,
            "hgis.primitives.points",
            &scene.points,
        );

        Ok(Self {
            polygons,
            polygon_vertex_count,
            round_joins,
            round_join_count,
            joins,
            join_count,
            segments,
            segment_count,
            points,
            point_count,
        })
    }

    /// 已上传 GPU 顶点/实例缓冲的容量字节数（各缓冲 `size()` 之和，用于 HUD 显存估算）。
    pub fn gpu_bytes(&self) -> u64 {
        [
            &self.polygons,
            &self.round_joins,
            &self.joins,
            &self.segments,
            &self.points,
        ]
        .into_iter()
        .filter_map(|buffer| buffer.as_ref())
        .map(wgpu::Buffer::size)
        .sum()
    }

    /// 是否没有任何可绘制图元。
    pub fn is_empty(&self) -> bool {
        self.polygon_vertex_count == 0
            && self.round_join_count == 0
            && self.join_count == 0
            && self.segment_count == 0
            && self.point_count == 0
    }

    /// 各类图元数量：`(面顶点数, 圆角连接数, 连接数, 线段数, 点数)`。
    pub fn counts(&self) -> (u32, u32, u32, u32, u32) {
        (
            self.polygon_vertex_count,
            self.round_join_count,
            self.join_count,
            self.segment_count,
            self.point_count,
        )
    }

    /// 在渲染通道中按顺序绘制全部批次（面 → 圆角连接 → 连接 → 线段 → 点）。
    ///
    /// 复用缓冲可能大于本次数据，因此绑定只覆盖本次有效元素的切片（按结构体字节大小截断）。
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, renderer: &'a PrimitiveRenderer) {
        pass.set_bind_group(0, &renderer.bind_group, &[]);
        if let Some(buffer) = &self.polygons {
            let end =
                (self.polygon_vertex_count as u64) * std::mem::size_of::<PolygonVertex>() as u64;
            pass.set_pipeline(&renderer.pipelines.polygons);
            pass.set_vertex_buffer(0, buffer.slice(..end));
            pass.draw(0..self.polygon_vertex_count, 0..1);
        }
        if let Some(buffer) = &self.round_joins {
            let end = (self.round_join_count as u64) * std::mem::size_of::<PointInstance>() as u64;
            pass.set_pipeline(&renderer.pipelines.points);
            pass.set_vertex_buffer(0, buffer.slice(..end));
            pass.draw(0..6, 0..self.round_join_count);
        }
        if let Some(buffer) = &self.joins {
            let end = (self.join_count as u64) * std::mem::size_of::<JoinInstance>() as u64;
            pass.set_pipeline(&renderer.pipelines.joins);
            pass.set_vertex_buffer(0, buffer.slice(..end));
            pass.draw(0..6, 0..self.join_count);
        }
        if let Some(buffer) = &self.segments {
            let end = (self.segment_count as u64) * std::mem::size_of::<SegmentInstance>() as u64;
            pass.set_pipeline(&renderer.pipelines.segments);
            pass.set_vertex_buffer(0, buffer.slice(..end));
            pass.draw(0..6, 0..self.segment_count);
        }
        if let Some(buffer) = &self.points {
            let end = (self.point_count as u64) * std::mem::size_of::<PointInstance>() as u64;
            pass.set_pipeline(&renderer.pipelines.points);
            pass.set_vertex_buffer(0, buffer.slice(..end));
            pass.draw(0..6, 0..self.point_count);
        }
    }
}
