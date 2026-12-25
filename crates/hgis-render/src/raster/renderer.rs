//! 栅格 GPU 渲染器（T0035）：栅格绘制管线（LUT 查表 / RGB 直通）、mipmap 生成管线、
//! 瓦片纹理上传与跨帧复用顶点缓冲。
//!
//! GPU 资源分层：
//! - [`RasterRenderer`]：管线、绑定组布局、mip 采样器与动态顶点缓冲（全局共享，可复用于多个目标纹理）；
//! - [`LayerGpu`]（每图层）：`256×1` LUT 纹理、参数 uniform 缓冲、采样器与瓦片表；
//! - [`GpuTile`]（每瓦片）：带完整 mip 链的 `Rgba8Unorm` 纹理与绑定组。
//!
//! 拉伸/色带切换只重写 LUT 纹理（1 KiB），瓦片纹理与绑定组保持不变；波段组合/值域变化由
//! 管理器失效瓦片后重新上传。

use std::borrow::Cow;
use std::collections::HashMap;

use hgis_core::{HgisError, Result};

use super::stretch::StretchLut;
use super::tile::{RasterTileKey, TileImage};
use super::{RasterFilter, RasterStyle};

const RASTER_SHADER: &str = include_str!("raster.wgsl");
const MIP_SHADER: &str = include_str!("mip.wgsl");

/// LUT 纹理宽度（256 级）。
const LUT_SIZE: u32 = 256;
/// 参数 uniform 字节数（`vec2<f32>` + `u32` + `f32` = 16）。
const PARAMS_BYTES: u64 = 16;
/// 初始顶点缓冲容量（字节，可容纳 64 个瓦片四边形）。
const INITIAL_VERTEX_BYTES: u64 = 64 * 4 * std::mem::size_of::<TileVertex>() as u64;

/// 栅格绘制参数（GPU uniform，与 `raster.wgsl` 的 `RasterParams` 布局一致）。
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct RasterParamsGpu {
    /// 目标视口像素尺寸（宽、高）。
    pub viewport: [f32; 2],
    /// 着色模式：0 = 单波段 LUT 查表；1 = RGB 直通（波段组合占位）。
    pub mode: u32,
    /// 图层不透明度（`0..=1`）。
    pub opacity: f32,
}

/// 瓦片四边形顶点（屏幕像素坐标 + 纹理坐标）。
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct TileVertex {
    /// 屏幕像素坐标（左上角原点，x 向右、y 向下）。
    pub position: [f32; 2],
    /// 纹理坐标（左上 (0,0) → 右下 (1,1)）。
    pub uv: [f32; 2],
}

const TILE_VERTEX_ATTRS: [wgpu::VertexAttribute; 2] = [
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 0,
        shader_location: 0,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 8,
        shader_location: 1,
    },
];

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<TileVertex>() == 16);
    assert!(offset_of!(TileVertex, position) == 0);
    assert!(offset_of!(TileVertex, uv) == 8);
    assert!(size_of::<RasterParamsGpu>() == PARAMS_BYTES as usize);
    assert!(offset_of!(RasterParamsGpu, viewport) == 0);
    assert!(offset_of!(RasterParamsGpu, mode) == 8);
    assert!(offset_of!(RasterParamsGpu, opacity) == 12);
};

/// 单个瓦片的 GPU 资源。
pub(crate) struct GpuTile {
    /// 纹理视图（保留底层 `wgpu::Texture` 的生命周期）。
    pub view: wgpu::TextureView,
    /// 绑定组：瓦片纹理 + 采样器 + LUT 纹理 + 图层参数。
    pub bind_group: wgpu::BindGroup,
    /// 估算字节数（含 mip 链，LRU 计费）。
    pub bytes: usize,
    /// 最近使用帧序号（GPU 预算淘汰用）。
    pub last_used: u64,
}

/// 单个图层的 GPU 资源（LUT、参数、采样器与瓦片表）。
pub(crate) struct LayerGpu {
    /// `256×1` LUT 纹理（`Rgba8Unorm`，`TEXTURE_BINDING | COPY_DST`）。
    pub lut: wgpu::Texture,
    /// LUT 纹理视图。
    pub lut_view: wgpu::TextureView,
    /// 参数 uniform 缓冲（`RasterParamsGpu`）。
    pub params: wgpu::Buffer,
    /// 瓦片采样器（按样式的过滤方式创建）。
    pub sampler: wgpu::Sampler,
    /// 当前采样器对应的过滤方式。
    pub filter: RasterFilter,
    /// 已上传瓦片（键为图层 + 层级 + 瓦片列/行）。
    pub tiles: HashMap<RasterTileKey, GpuTile>,
    /// LUT 是否需要重写（拉伸/色带变化时置位）。
    pub lut_dirty: bool,
}

/// 栅格渲染器：持有管线、绑定组布局与动态顶点缓冲；可复用于不同目标纹理。
pub struct RasterRenderer {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    mip_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    mip_layout: wgpu::BindGroupLayout,
    mip_sampler: wgpu::Sampler,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: u64,
}

impl std::fmt::Debug for RasterRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RasterRenderer")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl RasterRenderer {
    /// 创建渲染器（编译栅格绘制与 mipmap 生成两条管线）。`format` 为渲染目标纹理格式。
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let raster_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hgis.raster.shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(RASTER_SHADER)),
        });
        let mip_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hgis.raster.mip.shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(MIP_SHADER)),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hgis.raster.tile.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let raster_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hgis.raster.layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hgis.raster.pipeline"),
            layout: Some(&raster_layout),
            vertex: wgpu::VertexState {
                module: &raster_shader,
                entry_point: Some("vs_raster"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<TileVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &TILE_VERTEX_ATTRS,
                }],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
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
                module: &raster_shader,
                entry_point: Some("fs_raster"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let mip_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hgis.raster.mip.layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let mip_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hgis.raster.mip.pipeline-layout"),
            bind_group_layouts: &[&mip_layout],
            push_constant_ranges: &[],
        });
        let mip_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hgis.raster.mip.pipeline"),
            layout: Some(&mip_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &mip_shader,
                entry_point: Some("vs_mip"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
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
                module: &mip_shader,
                entry_point: Some("fs_mip"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let mip_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hgis.raster.mip.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.raster.vertices"),
            size: INITIAL_VERTEX_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            format,
            pipeline,
            mip_pipeline,
            bind_group_layout,
            mip_layout,
            mip_sampler,
            vertex_buffer,
            vertex_capacity: INITIAL_VERTEX_BYTES,
        }
    }

    /// 渲染目标格式。
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// 创建图层 GPU 资源并写入初始 LUT。
    pub(crate) fn create_layer(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        style: &RasterStyle,
        lut: &StretchLut,
    ) -> LayerGpu {
        let lut_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hgis.raster.lut"),
            size: wgpu::Extent3d {
                width: LUT_SIZE,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let lut_view = lut_texture.create_view(&wgpu::TextureViewDescriptor::default());
        write_lut_texture(queue, &lut_texture, lut);
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.raster.params"),
            size: PARAMS_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = create_sampler(device, style.filter);
        LayerGpu {
            lut: lut_texture,
            lut_view,
            params,
            sampler,
            filter: style.filter,
            tiles: HashMap::new(),
            lut_dirty: false,
        }
    }

    /// 重写图层的 LUT 纹理（1 KiB）并清除脏标记。
    pub(crate) fn write_lut(&self, queue: &wgpu::Queue, layer: &mut LayerGpu, lut: &StretchLut) {
        write_lut_texture(queue, &layer.lut, lut);
        layer.lut_dirty = false;
    }

    /// 写入图层参数（视口尺寸、着色模式与不透明度）。
    pub(crate) fn write_params(
        &self,
        queue: &wgpu::Queue,
        layer: &LayerGpu,
        viewport: (u32, u32),
        style: &RasterStyle,
    ) {
        let params = RasterParamsGpu {
            viewport: [viewport.0.max(1) as f32, viewport.1.max(1) as f32],
            mode: if style.bands.is_rgb() { 1 } else { 0 },
            opacity: style.opacity,
        };
        queue.write_buffer(&layer.params, 0, bytemuck::bytes_of(&params));
    }

    /// 过滤方式变化时重建采样器与已有瓦片的绑定组（不重传纹理）。
    pub(crate) fn rebuild_sampler(
        &self,
        device: &wgpu::Device,
        layer: &mut LayerGpu,
        style: &RasterStyle,
    ) {
        if layer.filter == style.filter {
            return;
        }
        layer.sampler = create_sampler(device, style.filter);
        layer.filter = style.filter;
        // 先按新采样器为全部已有瓦片创建绑定组，再逐个替换（避免可变/不可变借用冲突）。
        let rebuilt: Vec<(RasterTileKey, wgpu::BindGroup)> = layer
            .tiles
            .iter()
            .map(|(key, tile)| (*key, self.create_bind_group(device, layer, &tile.view)))
            .collect();
        for (key, bind_group) in rebuilt {
            if let Some(tile) = layer.tiles.get_mut(&key) {
                tile.bind_group = bind_group;
            }
        }
    }

    fn create_bind_group(
        &self,
        device: &wgpu::Device,
        layer: &LayerGpu,
        tile_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hgis.raster.tile.bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(tile_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&layer.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&layer.lut_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: layer.params.as_entire_binding(),
                },
            ],
        })
    }

    /// 创建瓦片纹理并生成完整 mip 链：`Rgba8Unorm`，第 0 级写入 `image`，
    /// 其余级别在 `encoder` 中编码渲染通道（逐级 2×2 盒式平均）。
    pub(crate) fn create_tile_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        image: &TileImage,
    ) -> Result<wgpu::Texture> {
        if image.is_empty() {
            return Err(HgisError::InvalidInput(format!(
                "瓦片图像为空: {}×{}",
                image.width, image.height
            )));
        }
        let mip_levels = image.width.max(image.height).max(1).ilog2() + 1;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hgis.raster.tile"),
            size: wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &image.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(image.width * 4),
                rows_per_image: Some(image.height),
            },
            wgpu::Extent3d {
                width: image.width,
                height: image.height,
                depth_or_array_layers: 1,
            },
        );
        if mip_levels > 1 {
            for level in 1..mip_levels {
                let source_view = texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("hgis.raster.mip.source"),
                    base_mip_level: level - 1,
                    mip_level_count: Some(1),
                    ..Default::default()
                });
                let target_view = texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("hgis.raster.mip.target"),
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..Default::default()
                });
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("hgis.raster.mip.bind-group"),
                    layout: &self.mip_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&source_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.mip_sampler),
                        },
                    ],
                });
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("hgis.raster.mip.pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.mip_pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        Ok(texture)
    }

    /// 上传一个瓦片：创建带完整 mip 链的纹理并建立绑定组（`bytes` 按 mip 链 ≈ 第 0 级 4/3 估算）。
    pub(crate) fn upload_tile(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        layer: &LayerGpu,
        image: &TileImage,
    ) -> Result<GpuTile> {
        let texture = self.create_tile_texture(device, queue, encoder, image)?;
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.create_bind_group(device, layer, &view);
        // mip 链总字节 ≈ 第 0 级的 4/3。
        let bytes = (image.width as usize * image.height as usize * 4 * 4) / 3;
        Ok(GpuTile {
            view,
            bind_group,
            bytes,
            last_used: 0,
        })
    }

    /// 把本帧全部瓦片四边形写入动态顶点缓冲（容量不足时 2 倍扩容）。
    pub(crate) fn write_vertices(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vertices: &[TileVertex],
    ) {
        if vertices.is_empty() {
            return;
        }
        let bytes: &[u8] = bytemuck::cast_slice(vertices);
        if self.vertex_capacity < bytes.len() as u64 {
            let capacity = (self.vertex_capacity * 2)
                .max(bytes.len() as u64)
                .next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hgis.raster.vertices"),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.vertex_capacity = capacity;
        }
        queue.write_buffer(&self.vertex_buffer, 0, bytes);
    }

    /// 开始栅格渲染通道（可选清屏）。
    pub(crate) fn begin_pass<'a>(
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
            label: Some("hgis.raster.pass"),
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

    /// 在渲染通道中绘制一个瓦片四边形（`first_vertex` 为四边形首顶点在顶点缓冲中的下标）。
    pub(crate) fn draw_tile<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        tile: &'a GpuTile,
        first_vertex: u32,
    ) {
        let stride = std::mem::size_of::<TileVertex>() as u64;
        let start = u64::from(first_vertex) * stride;
        let end = start + 4 * stride;
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &tile.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(start..end));
        pass.draw(0..4, 0..1);
    }
}

/// 把 LUT 写入 `256×1` `Rgba8Unorm` 纹理（1024 字节）。
fn write_lut_texture(queue: &wgpu::Queue, texture: &wgpu::Texture, lut: &StretchLut) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        lut.bytes(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(LUT_SIZE * 4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: LUT_SIZE,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
}

fn create_sampler(device: &wgpu::Device, filter: RasterFilter) -> wgpu::Sampler {
    let mode = match filter {
        RasterFilter::Nearest => wgpu::FilterMode::Nearest,
        RasterFilter::Linear => wgpu::FilterMode::Linear,
    };
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("hgis.raster.sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: mode,
        min_filter: mode,
        mipmap_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    })
}
