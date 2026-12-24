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

fn upload<T: bytemuck::Pod>(
    device: &wgpu::Device,
    label: &str,
    data: &[T],
) -> Option<wgpu::Buffer> {
    if data.is_empty() {
        return None;
    }
    Some(
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::VERTEX,
        }),
    )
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
    pub fn prepare(device: &wgpu::Device, scene: &PrimitiveScene) -> Result<Self> {
        scene.validate()?;

        let mut polygon_data: Vec<PolygonVertex> = Vec::new();
        for shape in &scene.polygons {
            polygon_data.extend(polygon_vertices(shape)?);
        }

        let LineGeometry {
            segments,
            joins,
            round_joins,
        } = build_line_geometry(&scene.lines)?;

        let prepared = Self {
            polygons: upload(device, "hgis.primitives.polygons", &polygon_data),
            polygon_vertex_count: polygon_data.len() as u32,
            round_joins: upload(device, "hgis.primitives.round-joins", &round_joins),
            round_join_count: round_joins.len() as u32,
            joins: upload(device, "hgis.primitives.joins", &joins),
            join_count: joins.len() as u32,
            segments: upload(device, "hgis.primitives.segments", &segments),
            segment_count: segments.len() as u32,
            points: upload(device, "hgis.primitives.points", &scene.points),
            point_count: scene.points.len() as u32,
        };
        Ok(prepared)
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
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, renderer: &'a PrimitiveRenderer) {
        pass.set_bind_group(0, &renderer.bind_group, &[]);
        if let Some(buffer) = &self.polygons {
            pass.set_pipeline(&renderer.pipelines.polygons);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..self.polygon_vertex_count, 0..1);
        }
        if let Some(buffer) = &self.round_joins {
            pass.set_pipeline(&renderer.pipelines.points);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..self.round_join_count);
        }
        if let Some(buffer) = &self.joins {
            pass.set_pipeline(&renderer.pipelines.joins);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..self.join_count);
        }
        if let Some(buffer) = &self.segments {
            pass.set_pipeline(&renderer.pipelines.segments);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..self.segment_count);
        }
        if let Some(buffer) = &self.points {
            pass.set_pipeline(&renderer.pipelines.points);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..self.point_count);
        }
    }
}
