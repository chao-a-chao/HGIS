//! 文字 GPU 渲染（T0036）：SDF 字形图集采样 + 屏幕空间导数抗锯齿。
//!
//! - 顶点：每字形一个实例（四个屏幕像素角点、UV 矩形、颜色），四个角点组成三角带四边形；
//!   位置/旋转/缩放都在 CPU 用 `f32` 预先算好，因此支持任意旋转与缩放，且同一渲染通道内
//!   可叠加多段文字（视口 uniform 仅在视口变化时更新）。
//! - 图集：`R8Unorm` 单通道纹理，`GlyphCache` 内容版本变化时整张上传；图集尺寸变化时重建纹理
//!   与绑定组。
//! - 片元：`fwidth(sdf)` 估计屏幕像素在 SDF 中的变化率，并以 UV 导数给出的解析下界
//!   兜底，`smoothstep` 重建覆盖率，与颜色 alpha 相乘后按标准 alpha 混合输出。

use std::borrow::Cow;

use cosmic_text::FontSystem;

use hgis_core::{HgisError, Result};

use super::cache::GlyphCache;
use super::shaper::TextLayout;

const TEXT_SHADER: &str = include_str!("text.wgsl");
/// 视口/图集参数 uniform 字节数（两个 `vec4<f32>`）。
const PARAMS_BYTES: u64 = 32;
/// 初始实例缓冲容量（字形数）。
const INITIAL_INSTANCES: u64 = 256;

/// 每个字形的 GPU 实例：四个屏幕像素角点（TL/TR/BL/BR）+ UV 矩形 + 颜色。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GlyphInstance {
    /// 四边形角点（屏幕像素，左上原点，y 向下）：TL、TR、BL、BR。
    pub corners: [[f32; 2]; 4],
    /// 图集 UV 矩形 `[u0, v0, u1, v1]`。
    pub uv: [f32; 4],
    /// 直通 alpha 颜色 `[r, g, b, a]`（0..=1）。
    pub color: [f32; 4],
}

const CORNER_ATTRS: [wgpu::VertexAttribute; 1] = [wgpu::VertexAttribute {
    format: wgpu::VertexFormat::Float32x2,
    offset: 0,
    shader_location: 0,
}];

const INSTANCE_ATTRS: [wgpu::VertexAttribute; 6] = [
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 0,
        shader_location: 1,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 8,
        shader_location: 2,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 16,
        shader_location: 3,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 24,
        shader_location: 4,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x4,
        offset: 32,
        shader_location: 5,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x4,
        offset: 48,
        shader_location: 6,
    },
];

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<GlyphInstance>() == 64);
    assert!(offset_of!(GlyphInstance, corners) == 0);
    assert!(offset_of!(GlyphInstance, uv) == 32);
    assert!(offset_of!(GlyphInstance, color) == 48);
};

/// 单位四边形角点（TL、TR、BL、BR），三角带顺序。
const CORNERS: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];

/// 文字放置参数：文本块左上角的屏幕位置、旋转（弧度，顺时针为正）与整体缩放。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextPlacement {
    /// 文本块左上角在目标中的屏幕像素坐标（左上原点，y 向下）。
    pub origin: [f32; 2],
    /// 旋转角度（弧度；屏幕坐标系 y 向下，正角度为顺时针）。
    pub rotation: f32,
    /// 整体缩放倍率（在排版字号基础上再缩放；> 0）。
    pub scale: f32,
}

impl Default for TextPlacement {
    fn default() -> Self {
        Self {
            origin: [0.0, 0.0],
            rotation: 0.0,
            scale: 1.0,
        }
    }
}

impl TextPlacement {
    /// 指定原点的放置参数（不旋转、不缩放）。
    pub fn new(origin: [f32; 2]) -> Self {
        Self {
            origin,
            ..Self::default()
        }
    }

    /// 设置旋转角度（弧度）。
    pub fn with_rotation(mut self, rotation: f32) -> Self {
        self.rotation = rotation;
        self
    }

    /// 设置整体缩放倍率。
    pub fn with_scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    /// 校验放置参数。
    pub fn validate(&self) -> Result<()> {
        if !self.origin[0].is_finite() || !self.origin[1].is_finite() {
            return Err(HgisError::InvalidInput(format!(
                "文字原点无效: {:?}",
                self.origin
            )));
        }
        if !self.rotation.is_finite() {
            return Err(HgisError::InvalidInput(format!(
                "文字旋转角度无效: {}",
                self.rotation
            )));
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "文字缩放倍率无效: {}（需为正有限值）",
                self.scale
            )));
        }
        Ok(())
    }
}

/// 单帧文字绘制统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextStats {
    /// 布局字形总数（含空格等空字形）。
    pub glyphs: usize,
    /// 实际绘制字形数（非空字形）。
    pub drawn: usize,
    /// 空字形数（空格/零宽字符，跳过绘制）。
    pub empty: usize,
    /// 本帧是否上传了图集纹理（图集版本变化或首次创建）。
    pub atlas_uploaded: bool,
    /// 本帧使用的图集版本号。
    pub atlas_version: u64,
    /// 图集当前字形数。
    pub atlas_glyphs: usize,
}

/// 校验并规整文字颜色（各分量钳制到 `0..=1`）。
fn normalize_color(color: [f32; 4]) -> Result<[f32; 4]> {
    if color.iter().any(|c| !c.is_finite()) {
        return Err(HgisError::InvalidInput(format!("文字颜色无效: {color:?}")));
    }
    Ok([
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
        color[3].clamp(0.0, 1.0),
    ])
}

/// 构建一段文字的 GPU 实例（纯 CPU，可独立测试）：确保布局中全部字形已缓存，
/// 按放置参数把每个字形的 SDF 位图四边形变换到屏幕空间。
///
/// 返回 `(实例列表, 空字形数)`；空字形（空格等）不生成实例。确保期间自动固定图集，
/// 本帧已用字形不会被同帧后续插入淘汰。
pub fn build_glyph_instances(
    font_system: &FontSystem,
    cache: &mut GlyphCache,
    layout: &TextLayout,
    placement: &TextPlacement,
    color: [f32; 4],
) -> Result<(Vec<GlyphInstance>, usize)> {
    placement.validate()?;
    let color = normalize_color(color)?;
    let base_size = cache.base_size();
    let (sin, cos) = placement.rotation.sin_cos();
    let pscale = placement.scale;
    let origin = placement.origin;
    let transform = |lx: f32, ly: f32| -> [f32; 2] {
        let sx = lx * pscale;
        let sy = ly * pscale;
        [
            origin[0] + sx * cos - sy * sin,
            origin[1] + sx * sin + sy * cos,
        ]
    };
    let mut instances: Vec<GlyphInstance> = Vec::with_capacity(layout.glyphs.len());
    let mut empty = 0usize;
    cache.begin_frame();
    let ensured: Result<()> = (|| {
        for glyph in &layout.glyphs {
            let key = super::atlas::GlyphKey::new(glyph.font_id, glyph.glyph_id);
            let entry = cache.ensure(font_system, key)?;
            if entry.is_empty {
                empty += 1;
                continue;
            }
            // 布局坐标为字号像素；先换算基础字号→字号，再由 transform 统一缩放/旋转到屏幕。
            let glyph_scale = glyph.font_size / base_size;
            let x0 = glyph.x + entry.left as f32 * glyph_scale;
            let y0 = glyph.y - entry.top as f32 * glyph_scale;
            let x1 = x0 + entry.width as f32 * glyph_scale;
            let y1 = y0 + entry.height as f32 * glyph_scale;
            instances.push(GlyphInstance {
                corners: [
                    transform(x0, y0),
                    transform(x1, y0),
                    transform(x0, y1),
                    transform(x1, y1),
                ],
                uv: entry.uv,
                color,
            });
        }
        Ok(())
    })();
    cache.end_frame();
    ensured?;
    Ok((instances, empty))
}

/// 文字渲染器：持有 SDF 管线、图集纹理与字形实例缓冲。
pub struct TextRenderer {
    format: wgpu::TextureFormat,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    corner_buffer: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    instance_capacity: u64,
    instance_count: u32,
    params_buffer: wgpu::Buffer,
    atlas_texture: Option<wgpu::Texture>,
    atlas_view: Option<wgpu::TextureView>,
    atlas_bind_group: Option<wgpu::BindGroup>,
    atlas_size: Option<(u32, u32)>,
    atlas_version: u64,
}

impl std::fmt::Debug for TextRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextRenderer")
            .field("format", &self.format)
            .field("instance_count", &self.instance_count)
            .field("instance_capacity", &self.instance_capacity)
            .field("atlas_size", &self.atlas_size)
            .field("atlas_version", &self.atlas_version)
            .finish_non_exhaustive()
    }
}

impl TextRenderer {
    /// 创建文字渲染器（编译 SDF 管线、创建角点/实例/参数缓冲与采样器）。
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hgis.text.shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(TEXT_SHADER)),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hgis.text.layout"),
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hgis.text.pipeline.layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hgis.text.pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_text"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[
                    wgpu::VertexBufferLayout {
                        array_stride: 8,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &CORNER_ATTRS,
                    },
                    wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<GlyphInstance>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &INSTANCE_ATTRS,
                    },
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_text"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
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
            multiview: None,
            cache: None,
        });

        let corner_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.text.corners"),
            size: std::mem::size_of_val(&CORNERS) as u64,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: true,
        });
        corner_buffer
            .slice(..)
            .get_mapped_range_mut()
            .copy_from_slice(bytemuck::cast_slice(&CORNERS));
        corner_buffer.unmap();

        let instance_capacity = INITIAL_INSTANCES * std::mem::size_of::<GlyphInstance>() as u64;
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.text.instances"),
            size: instance_capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hgis.text.params"),
            size: PARAMS_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hgis.text.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: 0.0,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });

        Self {
            format,
            pipeline,
            bind_group_layout,
            sampler,
            corner_buffer,
            instance_buffer,
            instance_capacity,
            instance_count: 0,
            params_buffer,
            atlas_texture: None,
            atlas_view: None,
            atlas_bind_group: None,
            atlas_size: None,
            atlas_version: u64::MAX,
        }
    }

    /// 目标纹理格式。
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// 当前已上传的图集版本（未上传过为 `u64::MAX`）。
    pub fn atlas_version(&self) -> u64 {
        self.atlas_version
    }

    /// 当前图集纹理尺寸（未创建为 `None`）。
    pub fn atlas_size(&self) -> Option<(u32, u32)> {
        self.atlas_size
    }

    /// 把字形缓存图集同步到 GPU：尺寸变化时重建纹理/绑定组；版本变化时整张上传 R8 数据。
    ///
    /// 返回本帧是否执行了上传。
    pub fn sync_atlas(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: &GlyphCache,
    ) -> bool {
        let atlas = cache.atlas();
        let size = (atlas.width(), atlas.height());
        let mut created = false;
        if self.atlas_size != Some(size) || self.atlas_texture.is_none() {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("hgis.text.atlas"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hgis.text.atlas.bind-group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.params_buffer.as_entire_binding(),
                    },
                ],
            });
            self.atlas_texture = Some(texture);
            self.atlas_view = Some(view);
            self.atlas_bind_group = Some(bind_group);
            self.atlas_size = Some(size);
            self.atlas_version = u64::MAX;
            created = true;
        }
        let upload = created || self.atlas_version != atlas.version();
        if upload {
            let Some(texture) = self.atlas_texture.as_ref() else {
                return false;
            };
            let row_bytes = size.0;
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let aligned = row_bytes.div_ceil(align) * align;
            let pixels = atlas.pixels();
            // `write_texture` 要求行距按 256 字节对齐：未对齐时重新排布。
            let staging = if aligned == row_bytes {
                None
            } else {
                let mut buffer = vec![0u8; aligned as usize * size.1 as usize];
                for y in 0..size.1 as usize {
                    let src = y * row_bytes as usize;
                    let dst = y * aligned as usize;
                    buffer[dst..dst + row_bytes as usize]
                        .copy_from_slice(&pixels[src..src + row_bytes as usize]);
                }
                Some(buffer)
            };
            let data = staging.as_deref().unwrap_or(pixels);
            let bytes_per_row = if staging.is_some() {
                aligned
            } else {
                row_bytes
            };
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(size.1),
                },
                wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
            );
            self.atlas_version = atlas.version();
        }
        upload
    }

    /// 准备一帧文字：确保布局中全部字形已缓存 → 生成屏幕空间四边形实例 → 写实例/视口缓冲 →
    /// 同步图集纹理。随后调用 [`TextRenderer::draw`] 在渲染通道中绘制。
    ///
    /// 字形确保期间自动固定图集（[`GlyphCache::begin_frame`]），本帧已用字形不会被同帧淘汰。
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport: (u32, u32),
        font_system: &FontSystem,
        cache: &mut GlyphCache,
        layout: &TextLayout,
        placement: &TextPlacement,
        color: [f32; 4],
    ) -> Result<TextStats> {
        placement.validate()?;
        if viewport.0 == 0 || viewport.1 == 0 {
            return Err(HgisError::InvalidInput(format!(
                "文字视口尺寸无效: {}×{}",
                viewport.0, viewport.1
            )));
        }
        let color = normalize_color(color)?;
        let (instances, empty) =
            build_glyph_instances(font_system, cache, layout, placement, color)?;

        // 写视口与图集参数 uniform（32 字节，每帧写入开销可忽略）。
        let atlas = cache.atlas();
        let params: [f32; 8] = [
            viewport.0 as f32,
            viewport.1 as f32,
            0.0,
            0.0,
            atlas.width() as f32,
            atlas.height() as f32,
            cache.spread(),
            0.0,
        ];
        queue.write_buffer(&self.params_buffer, 0, bytemuck::cast_slice(&params));

        // 写实例缓冲（容量不足时 2 倍扩容）。
        let bytes: &[u8] = bytemuck::cast_slice(&instances);
        if bytes.len() as u64 > self.instance_capacity {
            let capacity = (self.instance_capacity * 2)
                .max(bytes.len() as u64)
                .next_power_of_two();
            self.instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hgis.text.instances"),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = capacity;
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.instance_buffer, 0, bytes);
        }
        self.instance_count = instances.len() as u32;

        let atlas_uploaded = self.sync_atlas(device, queue, cache);
        Ok(TextStats {
            glyphs: layout.glyphs.len(),
            drawn: instances.len(),
            empty,
            atlas_uploaded,
            atlas_version: cache.atlas().version(),
            atlas_glyphs: cache.atlas().len(),
        })
    }

    /// 在渲染通道中绘制已准备的文字实例（需先调用 [`TextRenderer::prepare`]）。
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        if self.instance_count == 0 {
            return;
        }
        let Some(bind_group) = &self.atlas_bind_group else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.set_vertex_buffer(0, self.corner_buffer.slice(..));
        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
        pass.draw(0..4, 0..self.instance_count);
    }

    /// 便捷入口：准备并在新的渲染通道中绘制一段文字（`clear` 为 `Some` 时清屏，`None` 时叠加）。
    ///
    /// 返回本帧统计；调用方负责提交 `encoder`。
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        viewport: (u32, u32),
        clear: Option<wgpu::Color>,
        font_system: &FontSystem,
        cache: &mut GlyphCache,
        layout: &TextLayout,
        placement: &TextPlacement,
        color: [f32; 4],
    ) -> Result<TextStats> {
        let stats = self.prepare(
            device,
            queue,
            viewport,
            font_system,
            cache,
            layout,
            placement,
            color,
        )?;
        let load = match clear {
            Some(color) => wgpu::LoadOp::Clear(color),
            None => wgpu::LoadOp::Load,
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hgis.text.pass"),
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
        });
        self.draw(&mut pass);
        drop(pass);
        Ok(stats)
    }
}
