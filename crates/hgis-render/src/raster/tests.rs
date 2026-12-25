//! 栅格渲染测试（T0035）：值域/拉伸/色带 LUT、波段组合与瓦片归一化、LRU、数据源与 GeoTIFF 适配、
//! 层级选择/瓦片范围/四边形顶点，以及离屏 GPU 渲染验证（LUT、NoData、RGB、mipmap、拉伸切换、
//! 按需加载预算、GPU 预算淘汰）。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hgis_core::{HgisError, Result};
use hgis_data::{GeoTiff, RasterData, RasterDataType, RasterTile, RasterWindow};
use hgis_geom::Extent;

use super::manager::{
    RasterConfig, RasterLayer, RasterManager, RasterStats, push_tile_quad, select_level,
    visible_tile_range,
};
use super::renderer::{RasterRenderer, TileVertex};
use super::source::{RasterLevel, RasterTileSource, SyntheticRasterSource};
use super::stretch::{ColorRamp, RampStop, Stretch, StretchLut, ValueRange};
use super::tile::{BandCombination, RasterTileKey, TileImage, TileImageLru};
use super::{RasterFilter, RasterStyle};
use crate::camera::Camera;

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

fn extent(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Extent {
    Extent::new(min_x, min_y, max_x, max_y).expect("范围")
}

fn camera_at(center: (f64, f64), scale: f64, width: f64, height: f64) -> Camera {
    let mut camera = Camera::new(center.0, center.1, width, height).expect("相机");
    camera.set_scale(scale).expect("缩放");
    camera
}

fn ramp_black_white() -> ColorRamp {
    ColorRamp::new(vec![
        RampStop {
            t: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
        },
        RampStop {
            t: 1.0,
            color: [1.0, 1.0, 1.0, 1.0],
        },
    ])
    .expect("灰度色带")
}

fn ramp_red_blue() -> ColorRamp {
    ColorRamp::new(vec![
        RampStop {
            t: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
        },
        RampStop {
            t: 1.0,
            color: [0.0, 0.0, 1.0, 1.0],
        },
    ])
    .expect("红蓝色带")
}

/// 内存栅格层级（交错 f64 样本，行优先）。
#[derive(Clone)]
struct MemoryLevel {
    width: u32,
    height: u32,
    extent: Extent,
    scale: f64,
    data: Vec<f64>,
}

/// 内存栅格源：测试用，按窗口切片返回 `RasterTile`。
struct MemorySource {
    levels: Vec<MemoryLevel>,
    bands: u16,
    data_type: RasterDataType,
    nodata: Option<f64>,
}

impl MemorySource {
    fn single(width: u32, height: u32, values: Vec<f64>) -> Self {
        Self {
            levels: vec![MemoryLevel {
                width,
                height,
                extent: extent(0.0, 0.0, f64::from(width), f64::from(height)),
                scale: 1.0,
                data: values,
            }],
            bands: 1,
            data_type: RasterDataType::UInt8,
            nodata: None,
        }
    }

    fn with_nodata(mut self, nodata: f64) -> Self {
        self.nodata = Some(nodata);
        self
    }

    fn with_bands(mut self, bands: u16, data_type: RasterDataType) -> Self {
        self.bands = bands;
        self.data_type = data_type;
        self
    }

    /// 追加一个 2 倍降采样概览层（数据由基础层按 2×2 平均生成）。
    fn with_overview(mut self) -> Self {
        let base = self.levels.last().cloned().expect("至少有一层");
        let full_width = self.levels[0].width;
        let width = base.width.div_ceil(2).max(1);
        let height = base.height.div_ceil(2).max(1);
        let bands = self.bands as usize;
        let mut data = vec![0.0; width as usize * height as usize * bands];
        for row in 0..height {
            for col in 0..width {
                for band in 0..bands {
                    let mut sum = 0.0;
                    let mut count = 0.0;
                    for dy in 0..2u32 {
                        for dx in 0..2u32 {
                            let (sx, sy) = (col * 2 + dx, row * 2 + dy);
                            if sx < base.width && sy < base.height {
                                sum += base.data[((sy as usize * base.width as usize)
                                    + sx as usize)
                                    * bands
                                    + band];
                                count += 1.0;
                            }
                        }
                    }
                    data[((row as usize * width as usize) + col as usize) * bands + band] =
                        sum / count;
                }
            }
        }
        let scale = f64::from(width) / f64::from(full_width);
        self.levels.push(MemoryLevel {
            width,
            height,
            extent: base.extent,
            scale,
            data,
        });
        self
    }
}

impl RasterTileSource for MemorySource {
    fn level_count(&self) -> usize {
        self.levels.len()
    }

    fn level(&self, index: usize) -> Option<RasterLevel> {
        self.levels.get(index).map(|level| RasterLevel {
            width: level.width,
            height: level.height,
            extent: level.extent,
            scale: level.scale,
        })
    }

    fn bands(&self) -> u16 {
        self.bands
    }

    fn data_type(&self) -> RasterDataType {
        self.data_type
    }

    fn read_window(&self, level: usize, window: RasterWindow) -> Result<RasterTile> {
        let Some(info) = self.levels.get(level) else {
            return Err(HgisError::InvalidInput(format!("层级越界: {level}")));
        };
        let x0 = window.x.min(info.width);
        let y0 = window.y.min(info.height);
        let x1 = window.x.saturating_add(window.width).min(info.width);
        let y1 = window.y.saturating_add(window.height).min(info.height);
        let (width, height) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        let bands = self.bands as usize;
        let mut values = Vec::with_capacity(width as usize * height as usize * bands);
        for row in y0..y1 {
            for col in x0..x1 {
                let base = ((row as usize * info.width as usize) + col as usize) * bands;
                values.extend_from_slice(&info.data[base..base + bands]);
            }
        }
        let data = RasterData::from_f64_values(self.data_type, &values);
        Ok(RasterTile::new(
            width,
            height,
            self.bands,
            self.data_type,
            data,
            self.nodata,
        )?)
    }
}

/// 1 波段渐变源：值 = `(col * 3 + row * 5) % 256`。
fn gradient_source(width: u32, height: u32) -> MemorySource {
    let values: Vec<f64> = (0..height)
        .flat_map(|row| (0..width).map(move |col| f64::from((col * 3 + row * 5) % 256)))
        .collect();
    MemorySource::single(width, height, values)
}

fn create_test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..Default::default()
    });
    let adapter = crate::canvas::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .ok()?;
    crate::canvas::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hgis.raster.test.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()
}

struct Pixels {
    width: u32,
    data: Vec<[u8; 4]>,
}

impl Pixels {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.data[(y * self.width + x) as usize]
    }
}

/// 离屏渲染一帧并读回 RGBA8 像素。
#[allow(clippy::too_many_arguments)]
fn render_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut RasterRenderer,
    manager: &mut RasterManager,
    layers: &[RasterLayer],
    camera: &Camera,
    width: u32,
    height: u32,
    clear: Option<wgpu::Color>,
) -> (Pixels, RasterStats) {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.raster.test.target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.raster.test.encoder"),
    });
    let stats = manager
        .render_frame(
            renderer,
            device,
            queue,
            &mut encoder,
            &view,
            (width, height),
            clear,
            layers,
            camera,
        )
        .expect("渲染栅格帧");

    let unpadded = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.raster.test.readback"),
        size: u64::from(bytes_per_row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::wait())
        .expect("等待 GPU 完成失败");
    rx.recv().expect("读回通道关闭").expect("映射读回缓冲失败");
    let mapped = slice.get_mapped_range();
    let mut data = vec![[0u8; 4]; (width * height) as usize];
    for y in 0..height {
        for x in 0..width {
            let offset = (y * bytes_per_row + x * 4) as usize;
            data[(y * width + x) as usize] = [
                mapped[offset],
                mapped[offset + 1],
                mapped[offset + 2],
                mapped[offset + 3],
            ];
        }
    }
    drop(mapped);
    readback.unmap();
    (Pixels { width, data }, stats)
}

/// 在 `encoder` 中编码「纹理 mip 级 → 读回缓冲」拷贝，返回（缓冲, 对齐后的行字节数）。
fn encode_readback(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    mip: u32,
    width: u32,
    height: u32,
) -> (wgpu::Buffer, u32) {
    let unpadded = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.raster.test.mip-readback"),
        size: u64::from(bytes_per_row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    (readback, bytes_per_row)
}

/// 映射读回缓冲并提取像素（需已提交并等待 GPU 完成）。
fn read_buffer(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    width: u32,
    height: u32,
    bytes_per_row: u32,
) -> Vec<[u8; 4]> {
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::wait())
        .expect("等待 GPU 完成失败");
    rx.recv().expect("读回通道关闭").expect("映射读回缓冲失败");
    let mapped = slice.get_mapped_range();
    let mut data = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let offset = (y * bytes_per_row + x * 4) as usize;
            data.push([
                mapped[offset],
                mapped[offset + 1],
                mapped[offset + 2],
                mapped[offset + 3],
            ]);
        }
    }
    drop(mapped);
    buffer.unmap();
    data
}

fn assert_channel(pixel: [u8; 4], channel: usize, expected: u8, tolerance: u8, what: &str) {
    let diff = pixel[channel].abs_diff(expected);
    assert!(
        diff <= tolerance,
        "{what}: 通道 {channel} 期望 {expected} ± {tolerance}，实际 {pixel:?}"
    );
}

/// 断言整个 RGBA 像元（允许线性过滤在像元边界处的少量混合，默认 ±8）。
fn assert_pixel(pixel: [u8; 4], expected: [u8; 4], what: &str) {
    assert_pixel_with_tolerance(pixel, expected, 8, what);
}

fn assert_pixel_with_tolerance(pixel: [u8; 4], expected: [u8; 4], tolerance: u8, what: &str) {
    for (channel, &value) in expected.iter().enumerate() {
        assert_channel(pixel, channel, value, tolerance, what);
    }
}

// ---------------------------------------------------------------------------
// CPU：值域、拉伸、色带、LUT
// ---------------------------------------------------------------------------

#[test]
fn value_range_and_stretch_math() {
    let range = ValueRange::new(0.0, 255.0).expect("值域");
    assert!((range.normalize(0.0) - 0.0).abs() < 1e-6);
    assert!((range.normalize(255.0) - 1.0).abs() < 1e-6);
    assert!((range.normalize(127.5) - 0.5).abs() < 1e-6);
    assert_eq!(range.normalize(-10.0), 0.0, "越界钳制到 0");
    assert_eq!(range.normalize(300.0), 1.0, "越界钳制到 1");
    assert_eq!(range.normalize(f64::NAN), 0.0);
    assert_eq!(range.normalize(f64::INFINITY), 0.0);
    assert!((range.denormalize(0.5) - 127.5).abs() < 1e-9);

    assert!(ValueRange::new(10.0, 10.0).is_err());
    assert!(ValueRange::new(10.0, 5.0).is_err());
    assert!(ValueRange::new(f64::NAN, 5.0).is_err());

    assert_eq!(ValueRange::full(RasterDataType::UInt8), range);
    assert_eq!(ValueRange::full(RasterDataType::UInt16).max, 65535.0);
    assert_eq!(ValueRange::full(RasterDataType::Int8).min, -128.0);
    assert_eq!(ValueRange::full(RasterDataType::Int16).min, -32768.0);
    assert_eq!(ValueRange::full(RasterDataType::Float32).max, 1.0);

    let stretch = Stretch::linear(50.0, 150.0).expect("拉伸");
    assert!((stretch.apply(50.0) - 0.0).abs() < 1e-6);
    assert!((stretch.apply(100.0) - 0.5).abs() < 1e-6);
    assert!((stretch.apply(150.0) - 1.0).abs() < 1e-6);
    assert_eq!(stretch.apply(0.0), 0.0, "下限外钳制");
    assert_eq!(stretch.apply(255.0), 1.0, "上限外钳制");
    assert_eq!(stretch.apply(f64::NAN), 0.0);
    assert!(Stretch::linear(10.0, 10.0).is_err());
    assert!(Stretch::linear(f64::NAN, 10.0).is_err());
    assert!(Stretch::linear(0.0, f64::INFINITY).is_err());
    assert!(Stretch::Linear { min: 5.0, max: 1.0 }.validate().is_err());
    stretch.validate().expect("合法拉伸");
}

#[test]
fn color_ramp_validation_and_sampling() {
    let gray = ColorRamp::grayscale();
    assert_eq!(gray.sample(0.0), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(gray.sample(1.0), [1.0, 1.0, 1.0, 1.0]);
    let mid = gray.sample(0.5);
    assert!((mid[0] - 0.5).abs() < 1e-6);
    assert!((mid[3] - 1.0).abs() < 1e-6);
    assert_eq!(gray.sample(-1.0), [0.0, 0.0, 0.0, 1.0], "下越界钳制");
    assert_eq!(gray.sample(2.0), [1.0, 1.0, 1.0, 1.0], "上越界钳制");
    assert_eq!(gray.sample(f32::NAN), [0.0, 0.0, 0.0, 1.0]);

    let ramp = ramp_red_blue();
    let mid = ramp.sample(0.5);
    assert!((mid[0] - 0.5).abs() < 1e-6 && mid[1].abs() < 1e-6 && (mid[2] - 0.5).abs() < 1e-6);
    assert_eq!(ramp.sample(0.0), [1.0, 0.0, 0.0, 1.0]);

    let elevation = ColorRamp::elevation();
    assert_eq!(elevation.stops().len(), 4);
    assert!(
        elevation
            .stops()
            .windows(2)
            .all(|pair| pair[0].t < pair[1].t)
    );

    assert!(ColorRamp::new(vec![]).is_err());
    assert!(
        ColorRamp::new(vec![RampStop {
            t: 0.0,
            color: [0.0; 4]
        }])
        .is_err(),
        "至少 2 个色标"
    );
    assert!(
        ColorRamp::new(vec![
            RampStop {
                t: 0.5,
                color: [0.0; 4]
            },
            RampStop {
                t: 0.5,
                color: [1.0; 4]
            },
        ])
        .is_err(),
        "位置必须严格升序"
    );
    assert!(
        ColorRamp::new(vec![
            RampStop {
                t: -0.1,
                color: [0.0; 4]
            },
            RampStop {
                t: 1.0,
                color: [1.0; 4]
            },
        ])
        .is_err(),
        "位置需在 0..=1"
    );
    assert!(
        ColorRamp::new(vec![
            RampStop {
                t: 0.0,
                color: [1.5, 0.0, 0.0, 1.0]
            },
            RampStop {
                t: 1.0,
                color: [1.0; 4]
            },
        ])
        .is_err(),
        "颜色需在 0..=1"
    );
}

#[test]
fn stretch_lut_linear_mapping_and_rebuild() {
    let range = ValueRange::new(0.0, 255.0).expect("值域");
    let ramp = ramp_black_white();

    // 全域拉伸：恒等映射（LUT[i] 灰度 = i）
    let identity = StretchLut::build(&Stretch::linear(0.0, 255.0).expect("拉伸"), &ramp, range);
    assert_eq!(identity.entries().len(), 256);
    assert_eq!(identity.bytes().len(), 1024);
    assert_eq!(identity.entries()[0], [0, 0, 0, 255]);
    assert_eq!(identity.entries()[255], [255, 255, 255, 255]);
    assert_eq!(identity.entries()[128], [128, 128, 128, 255]);
    assert_eq!(identity.sample(0.5)[0], 128);
    assert_eq!(identity.sample(0.0)[0], 0);
    assert_eq!(identity.sample(1.0)[0], 255);
    assert_eq!(identity.sample(f32::NAN)[0], 0);

    // 拉伸 (50, 150)：数据值 50 → 色带 0（黑）；150 → 色带 1（白）；中间线性
    let stretched = StretchLut::build(&Stretch::linear(50.0, 150.0).expect("拉伸"), &ramp, range);
    assert_eq!(stretched.entries()[0], [0, 0, 0, 255], "低于下限 → 黑");
    assert_eq!(stretched.entries()[50], [0, 0, 0, 255], "下限 → 黑");
    assert_eq!(stretched.entries()[150], [255, 255, 255, 255], "上限 → 白");
    assert_eq!(
        stretched.entries()[255],
        [255, 255, 255, 255],
        "高于上限 → 白"
    );
    assert_eq!(stretched.entries()[100][0], 128, "中点 → 128");
    assert!(
        stretched
            .entries()
            .windows(2)
            .all(|pair| pair[0][0] <= pair[1][0])
    );
    assert_ne!(identity.entries(), stretched.entries());

    // 色带切换：同值域/拉伸，红蓝色带
    let colored = StretchLut::build(
        &Stretch::linear(0.0, 255.0).expect("拉伸"),
        &ramp_red_blue(),
        range,
    );
    assert_eq!(colored.entries()[0], [255, 0, 0, 255]);
    assert_eq!(colored.entries()[255], [0, 0, 255, 255]);
    assert_eq!(colored.entries()[128], [127, 0, 128, 255]);

    // 值域与拉伸范围独立：值域 (0, 1000)、拉伸 (0, 500) → 索引 128 对应数据值 ≈ 502 → 白
    let other = StretchLut::build(
        &Stretch::linear(0.0, 500.0).expect("拉伸"),
        &ramp,
        ValueRange::new(0.0, 1000.0).expect("值域"),
    );
    assert_eq!(other.entries()[0], [0, 0, 0, 255]);
    assert_eq!(other.entries()[128], [255, 255, 255, 255]);
    assert_eq!(other.entries()[255], [255, 255, 255, 255]);
}

#[test]
fn band_combination_and_tile_normalization() {
    assert_eq!(BandCombination::Single(2).bands(), [2, 2, 2]);
    assert_eq!(
        BandCombination::Rgb {
            red: 0,
            green: 1,
            blue: 2
        }
        .bands(),
        [0, 1, 2]
    );
    assert!(!BandCombination::Single(0).is_rgb());
    assert!(
        BandCombination::Rgb {
            red: 0,
            green: 1,
            blue: 2
        }
        .is_rgb()
    );
    BandCombination::Single(1).validate(3).expect("合法波段");
    assert!(BandCombination::Single(3).validate(3).is_err());
    assert!(
        BandCombination::Rgb {
            red: 0,
            green: 1,
            blue: 5
        }
        .validate(3)
        .is_err()
    );

    // 2×2、3 波段：像素 (0,0)=(0,10,200)，(1,0)=(255,20,100)，(0,1)=NoData，(1,1)=(128,30,50)
    let values = vec![
        0.0, 10.0, 200.0, 255.0, 20.0, 100.0, 9.0, 9.0, 9.0, 128.0, 30.0, 50.0,
    ];
    let data = RasterData::from_f64_values(RasterDataType::UInt8, &values);
    let tile = RasterTile::new(2, 2, 3, RasterDataType::UInt8, data, Some(9.0)).expect("瓦片");
    let range = ValueRange::new(0.0, 255.0).expect("值域");

    let image =
        TileImage::from_raster_tile(&tile, BandCombination::Single(1), range).expect("归一化");
    assert_eq!(image.width, 2);
    assert_eq!(image.height, 2);
    assert_eq!(image.bytes(), 16);
    assert_eq!(image.pixel(0, 0), Some([10, 10, 10, 255]));
    assert_eq!(image.pixel(1, 0), Some([20, 20, 20, 255]));
    assert_eq!(image.pixel(0, 1), Some([0, 0, 0, 0]), "NoData → 透明");
    assert_eq!(image.pixel(1, 1), Some([30, 30, 30, 255]));
    assert_eq!(image.pixel(2, 0), None, "越界");

    let image = TileImage::from_raster_tile(
        &tile,
        BandCombination::Rgb {
            red: 0,
            green: 1,
            blue: 2,
        },
        range,
    )
    .expect("归一化");
    assert_eq!(image.pixel(0, 0), Some([0, 10, 200, 255]));
    assert_eq!(image.pixel(1, 0), Some([255, 20, 100, 255]));
    assert_eq!(image.pixel(0, 1), Some([0, 0, 0, 0]));
    assert_eq!(image.pixel(1, 1), Some([128, 30, 50, 255]));

    let image = TileImage::from_raster_tile(
        &tile,
        BandCombination::Single(0),
        ValueRange::new(0.0, 510.0).expect("值域"),
    )
    .expect("归一化");
    assert_eq!(image.pixel(1, 1), Some([64, 64, 64, 255]));

    assert!(TileImage::from_raster_tile(&tile, BandCombination::Single(3), range).is_err());

    // 浮点 NaN 视为无效（透明）
    let float_values = vec![f64::NAN, 0.5, 0.25, 1.0];
    let float_data = RasterData::from_f64_values(RasterDataType::Float32, &float_values);
    let float_tile =
        RasterTile::new(2, 2, 1, RasterDataType::Float32, float_data, None).expect("浮点瓦片");
    let image = TileImage::from_raster_tile(
        &float_tile,
        BandCombination::Single(0),
        ValueRange::new(0.0, 1.0).expect("值域"),
    )
    .expect("归一化");
    assert_eq!(image.pixel(0, 0), Some([0, 0, 0, 0]), "NaN → 透明");
    assert_eq!(image.pixel(1, 0), Some([128, 128, 128, 255]));
    assert_eq!(image.pixel(0, 1), Some([64, 64, 64, 255]));
    assert_eq!(image.pixel(1, 1), Some([255, 255, 255, 255]));

    let empty = RasterTile::new(0, 0, 1, RasterDataType::UInt8, RasterData::U8(vec![]), None)
        .expect("空瓦片");
    let image =
        TileImage::from_raster_tile(&empty, BandCombination::Single(0), range).expect("空图");
    assert!(image.is_empty());
    assert_eq!(image.bytes(), 0);
}

#[test]
fn tile_image_lru_eviction_and_layer_invalidation() {
    let image = |value: u8| -> Arc<TileImage> {
        Arc::new(TileImage {
            width: 2,
            height: 2,
            rgba: vec![value; 16],
        })
    };
    // 每个条目 16 字节；预算 32 → 最多 2 条
    let mut lru = TileImageLru::new(32);
    assert!(lru.is_empty());
    assert_eq!(lru.budget(), 32);
    let k1 = RasterTileKey::new(1, 0, 0, 0);
    let k2 = RasterTileKey::new(1, 0, 1, 0);
    let k3 = RasterTileKey::new(1, 0, 2, 0);
    let k4 = RasterTileKey::new(2, 0, 0, 0);

    assert!(lru.insert(k1, image(1)));
    assert!(lru.insert(k2, image(2)));
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.used_bytes(), 32);
    // 访问 k1 → k2 成为最久未用
    assert_eq!(lru.get(k1).expect("命中").rgba[0], 1);
    assert_eq!(lru.hits(), 1);
    assert_eq!(lru.misses(), 0);
    assert!(lru.get(k3).is_none());
    assert_eq!(lru.misses(), 1);
    // 插入 k3 淘汰 k2
    assert!(lru.insert(k3, image(3)));
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.evictions(), 1);
    assert!(lru.peek(k2).is_none(), "k2 应被淘汰");
    assert!(lru.peek(k1).is_some());
    assert!(lru.peek(k3).is_some());
    assert_eq!(lru.used_bytes(), 32);

    // 重复插入同一键：替换字节数，不重复计费
    assert!(lru.insert(k1, image(9)));
    assert_eq!(lru.len(), 2);
    assert_eq!(lru.used_bytes(), 32);

    // 单条超过预算 → 拒绝缓存
    let big = Arc::new(TileImage {
        width: 8,
        height: 8,
        rgba: vec![0; 256],
    });
    assert!(!lru.insert(k4, big));
    assert_eq!(lru.len(), 2);

    // 按图层移除
    assert!(lru.insert(k4, image(4)));
    lru.remove_layer(1);
    assert!(lru.peek(k1).is_none());
    assert!(lru.peek(k3).is_none());
    assert_eq!(lru.used_bytes(), 16, "只剩图层 2 的条目");

    // 清空保留统计
    let hits_before = lru.hits();
    lru.clear();
    assert!(lru.is_empty());
    assert_eq!(lru.used_bytes(), 0);
    assert_eq!(lru.hits(), hits_before);

    // 预算为 0 不缓存
    let mut zero = TileImageLru::new(0);
    assert!(!zero.insert(k1, image(1)));
    assert!(zero.is_empty());
}

#[test]
fn raster_level_pixel_world_roundtrip_and_quad_vertices() {
    let level = RasterLevel {
        width: 100,
        height: 50,
        extent: extent(1000.0, 2000.0, 2000.0, 2500.0),
        scale: 1.0,
    };
    let (wx, wy) = level.pixel_to_world(0.0, 0.0);
    assert_eq!((wx, wy), (1000.0, 2500.0), "左上角");
    let (wx, wy) = level.pixel_to_world(100.0, 50.0);
    assert_eq!((wx, wy), (2000.0, 2000.0), "右下角");
    let (px, py) = level.world_to_pixel(1500.0, 2250.0);
    assert!((px - 50.0).abs() < 1e-9 && (py - 25.0).abs() < 1e-9);
    let (px, py) = level.world_to_pixel(1000.0, 2500.0);
    assert_eq!((px, py), (0.0, 0.0));

    let rect = level.pixel_rect_extent(10.0, 5.0, 20.0, 15.0);
    assert_eq!(rect, extent(1100.0, 2350.0, 1200.0, 2450.0));

    // 四边形顶点：TL/TR/BL/BR 与 UV 对应
    let level = RasterLevel {
        width: 2,
        height: 2,
        extent: extent(0.0, 0.0, 2.0, 2.0),
        scale: 1.0,
    };
    let camera = camera_at((1.0, 1.0), 32.0, 64.0, 64.0);
    let mut vertices: Vec<TileVertex> = Vec::new();
    push_tile_quad(&level, 0.0, 0.0, 1.0, 1.0, &camera, &mut vertices);
    assert_eq!(vertices.len(), 4);
    let positions: Vec<[f32; 2]> = vertices.iter().map(|v| v.position).collect();
    assert_eq!(
        positions,
        vec![[0.0, 0.0], [32.0, 0.0], [0.0, 32.0], [32.0, 32.0]]
    );
    let uvs: Vec<[f32; 2]> = vertices.iter().map(|v| v.uv).collect();
    assert_eq!(uvs, vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]);
}

#[test]
fn level_selection_and_visible_tile_range() {
    let extent_1000 = extent(0.0, 0.0, 1000.0, 1000.0);
    let levels: Vec<RasterLevel> = [1.0, 0.5, 0.25, 0.125]
        .iter()
        .map(|&scale| RasterLevel {
            width: (1000.0 * scale) as u32,
            height: (1000.0 * scale) as u32,
            extent: extent_1000,
            scale,
        })
        .collect();
    assert_eq!(select_level(&levels, 1.0), 0, "1:1 用基础层");
    assert_eq!(select_level(&levels, 2.0), 0, "放大超过基础层仍用基础层");
    assert_eq!(select_level(&levels, 0.6), 0, "0.6 需基础层");
    assert_eq!(select_level(&levels, 0.5), 1);
    assert_eq!(select_level(&levels, 0.3), 1, "0.3 取 0.5 概览");
    assert_eq!(select_level(&levels, 0.25), 2);
    assert_eq!(select_level(&levels, 0.13), 2);
    assert_eq!(select_level(&levels, 0.1), 3, "最粗层 0.125 仍满足");
    assert_eq!(select_level(&levels, 0.01), 3, "比最粗层还小 → 取最粗层");

    // 非 1:1 基础分辨率：2000px 覆盖 1000 世界单位 → 2 px/单位
    let dense = vec![
        RasterLevel {
            width: 2000,
            height: 2000,
            extent: extent_1000,
            scale: 1.0,
        },
        RasterLevel {
            width: 1000,
            height: 1000,
            extent: extent_1000,
            scale: 0.5,
        },
    ];
    assert_eq!(select_level(&dense, 0.5), 0, "need = 2 × 0.5 = 1 → 基础层");
    assert_eq!(select_level(&dense, 0.25), 1, "need = 0.5 → 概览层");
    assert_eq!(select_level(&dense, 0.1), 1, "need = 0.2 → 最粗层 0.5");

    // 可见瓦片范围：1024×1024、256px 瓦片 → 4×4 网格
    let level = RasterLevel {
        width: 1024,
        height: 1024,
        extent: extent(0.0, 0.0, 1024.0, 1024.0),
        scale: 1.0,
    };
    let camera = camera_at((512.0, 512.0), 1.0, 512.0, 512.0);
    assert_eq!(
        visible_tile_range(&level, 256, 4, 4, &camera, 0),
        (1, 3, 1, 3)
    );
    assert_eq!(
        visible_tile_range(&level, 256, 4, 4, &camera, 1),
        (0, 4, 0, 4)
    );
    let corner = camera_at((0.0, 0.0), 1.0, 512.0, 512.0);
    assert_eq!(
        visible_tile_range(&level, 256, 4, 4, &corner, 0),
        (0, 1, 3, 4)
    );
    let far = camera_at((10_000.0, 10_000.0), 1.0, 512.0, 512.0);
    assert_eq!(visible_tile_range(&level, 256, 4, 4, &far, 0), (0, 0, 0, 0));
}

#[test]
fn synthetic_source_levels_windows_and_values() {
    let source =
        SyntheticRasterSource::new(extent(0.0, 0.0, 1024.0, 768.0), 1024, 768, 2).expect("合成源");
    let levels = source.levels();
    assert_eq!(levels.len(), 3, "1024×768 → 512×384 → 256×192");
    assert_eq!((levels[0].width, levels[0].height), (1024, 768));
    assert_eq!((levels[1].width, levels[1].height), (512, 384));
    assert_eq!((levels[2].width, levels[2].height), (256, 192));
    assert!((levels[0].scale - 1.0).abs() < 1e-12);
    assert!((levels[1].scale - 0.5).abs() < 1e-12);
    assert!((levels[2].scale - 0.25).abs() < 1e-12);
    assert_eq!(levels[0].extent, extent(0.0, 0.0, 1024.0, 768.0));
    assert_eq!(source.level_count(), 3);
    assert_eq!(source.bands(), 2);
    assert_eq!(source.data_type(), RasterDataType::UInt8);
    assert_eq!(source.fingerprint(), 0);
    assert!(source.level(3).is_none());

    let tile = source
        .read_window(0, RasterWindow::new(100, 50, 8, 4))
        .expect("读窗口");
    assert_eq!((tile.width, tile.height, tile.bands), (8, 4, 2));
    assert_eq!(tile.data_type, RasterDataType::UInt8);
    let again = source
        .read_window(0, RasterWindow::new(100, 50, 8, 4))
        .expect("读窗口");
    assert_eq!(tile.data, again.data, "同窗口结果确定");
    assert_ne!(tile.value(0, 0, 0), tile.value(1, 0, 0), "不同波段值不同");

    let edge = source
        .read_window(0, RasterWindow::new(1020, 764, 8, 8))
        .expect("边缘窗口");
    assert_eq!((edge.width, edge.height), (4, 4));
    let empty = source
        .read_window(0, RasterWindow::new(2000, 0, 8, 8))
        .expect("越界窗口");
    assert!(empty.is_empty());

    let overview = source
        .read_window(2, RasterWindow::new(0, 0, 256, 192))
        .expect("概览整层");
    assert_eq!((overview.width, overview.height), (256, 192));

    assert!(
        source
            .read_window(9, RasterWindow::new(0, 0, 1, 1))
            .is_err()
    );
    assert!(SyntheticRasterSource::new(extent(0.0, 0.0, 10.0, 10.0), 0, 10, 1).is_err());
    assert!(SyntheticRasterSource::new(extent(0.0, 0.0, 10.0, 10.0), 10, 10, 0).is_err());
}

// ---------------------------------------------------------------------------
// GeoTIFF 适配（最小未压缩 TIFF 写入临时文件）
// ---------------------------------------------------------------------------

struct TempFile {
    path: std::path::PathBuf,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 最小小端 TIFF：未压缩 8 位单波段、条带、ModelPixelScale(1,1,0) + Tiepoint(0,0,0 → 100,200,0)。
fn minimal_geotiff(width: u32, height: u32, values: &[u8]) -> Vec<u8> {
    assert_eq!(values.len(), (width * height) as usize);
    let entry_count: u16 = 11;
    let ifd_offset: u32 = 8;
    let ifd_size = 2 + u32::from(entry_count) * 12 + 4;
    let scale_offset = ifd_offset + ifd_size;
    let tie_offset = scale_offset + 24;
    let data_offset = tie_offset + 48;
    let mut out = Vec::new();
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&ifd_offset.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    let mut entry = |tag: u16, ty: u16, count: u32, value: u32| {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    };
    entry(256, 4, 1, width);
    entry(257, 4, 1, height);
    entry(258, 3, 1, 8);
    entry(259, 3, 1, 1);
    entry(262, 3, 1, 1);
    entry(273, 4, 1, data_offset);
    entry(277, 3, 1, 1);
    entry(278, 4, 1, height);
    entry(279, 4, 1, width * height);
    entry(33550, 12, 3, scale_offset);
    entry(33922, 12, 6, tie_offset);
    out.extend_from_slice(&0u32.to_le_bytes());
    for value in [1.0f64, 1.0, 0.0] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    for value in [0.0f64, 0.0, 0.0, 100.0, 200.0, 0.0] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(values);
    out
}

#[test]
fn geotiff_implements_raster_tile_source() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "hgis-render-raster-{}-{nanos}.tif",
        std::process::id()
    ));
    let values: Vec<u8> = (0..16).map(|v| (v * 16) as u8).collect();
    std::fs::write(&path, minimal_geotiff(4, 4, &values)).expect("写入测试 TIFF");
    let _cleanup = TempFile { path: path.clone() };

    let raster = GeoTiff::open(&path).expect("打开测试 GeoTIFF");
    let source: &dyn RasterTileSource = &raster;
    assert_eq!(source.level_count(), 1);
    assert_eq!(source.bands(), 1);
    assert_eq!(source.data_type(), RasterDataType::UInt8);
    let level = source.level(0).expect("基础层");
    assert_eq!((level.width, level.height), (4, 4));
    assert!((level.scale - 1.0).abs() < 1e-12);
    assert_eq!(level.extent, extent(100.0, 196.0, 104.0, 200.0));
    assert!(source.level(1).is_none());

    let tile = source
        .read_window(0, RasterWindow::new(1, 1, 2, 2))
        .expect("读取窗口");
    assert_eq!((tile.width, tile.height, tile.bands), (2, 2, 1));
    // 索引 (row=1, col=1) → 1*4+1 = 5 → 5×16 = 80
    assert_eq!(tile.value(0, 0, 0), Some(80.0));
    assert_eq!(tile.value(0, 1, 1), Some(f64::from(values[2 * 4 + 2])));

    let clipped = source
        .read_window(0, RasterWindow::new(2, 2, 8, 8))
        .expect("越界裁剪");
    assert_eq!((clipped.width, clipped.height), (2, 2));
    assert!(
        source
            .read_window(3, RasterWindow::new(0, 0, 1, 1))
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// GPU 离屏渲染
// ---------------------------------------------------------------------------

#[test]
fn gpu_lut_stretch_nodata_opacity_and_filter() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过栅格 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = RasterRenderer::new(&device, format);
    assert_eq!(renderer.format(), format);
    let mut manager = RasterManager::new(
        RasterConfig::new()
            .with_prefetch_tiles(0)
            .with_max_uploads_per_frame(8),
    );

    // 2×2 单波段：值 [0, 255; 128, NoData=9]；世界范围 (0,0)-(2,2)，每个像元占 32×32 屏幕像素
    let source =
        Arc::new(MemorySource::single(2, 2, vec![0.0, 255.0, 128.0, 9.0]).with_nodata(9.0));
    let camera = camera_at((1.0, 1.0), 32.0, 64.0, 64.0);
    let layer = RasterLayer::new(1, "dem", source)
        .with_style(RasterStyle::new(RasterDataType::UInt8, ramp_black_white()));
    layer.validate().expect("图层校验");

    let (pixels, stats) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats.visible_layers, 1);
    assert_eq!(stats.tiles, 1);
    assert_eq!(stats.ready, 1);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.uploads, 1);
    assert_eq!(stats.drawn, 1);
    assert_eq!(stats.draw_calls, 1);
    assert_eq!(stats.lut_updates, 1);
    assert_eq!(stats.gpu_tiles, 1);
    assert_eq!(stats.per_layer.len(), 1);
    assert_eq!(stats.per_layer[0].level, 0);

    // 像元中心采样：线性过滤在 32× 放大下会在像元边界处与邻元混合 ≤ ~2%（±8 容差）；
    // (0,0)=0 黑、(1,0)=255 白、(0,1)=128 中灰、(1,1)=NoData 透明
    assert_pixel(pixels.at(15, 15), [0, 0, 0, 255], "值 0 → 黑");
    assert_pixel(pixels.at(48, 16), [255, 255, 255, 255], "值 255 → 白");
    assert_channel(pixels.at(16, 48), 0, 128, 8, "值 128 → 中灰");
    assert_eq!(pixels.at(48, 48)[3], 0, "NoData 像元应透明");

    // 第二帧同样式：不重传、不重写 LUT
    let (_, stats2) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats2.uploads, 0, "缓存命中不重传瓦片");
    assert_eq!(stats2.lut_updates, stats.lut_updates, "样式未变不重写 LUT");
    assert_eq!(stats2.drawn, 1);
    assert_eq!(stats2.gpu_tiles, 1);

    // 不透明度 0.5：只写参数，不重传、不重写 LUT
    let half = layer
        .clone()
        .with_style(RasterStyle::new(RasterDataType::UInt8, ramp_black_white()).with_opacity(0.5));
    let (pixels, stats3) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&half),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats3.uploads, 0);
    assert_eq!(stats3.lut_updates, stats.lut_updates);
    assert_channel(pixels.at(48, 16), 0, 128, 4, "白色 × 0.5 不透明度");
    assert_channel(pixels.at(48, 16), 3, 128, 4, "alpha × 0.5");

    // 拉伸切换为 (0, 128)：值 128 → 白；只重写 LUT（1 KiB），不重传瓦片
    let stretched = layer.clone().with_style(
        RasterStyle::new(RasterDataType::UInt8, ramp_black_white())
            .with_stretch(Stretch::linear(0.0, 128.0).expect("拉伸")),
    );
    let (pixels, stats4) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&stretched),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats4.uploads, 0, "拉伸切换不应重传瓦片");
    assert_eq!(stats4.lut_updates, stats.lut_updates + 1, "仅重写 LUT");
    assert_eq!(stats4.gpu_tiles, 1);
    assert_pixel(pixels.at(15, 15), [0, 0, 0, 255], "值 0 仍为黑");
    assert_pixel(pixels.at(16, 48), [255, 255, 255, 255], "值 128 拉伸后为白");
    assert_eq!(pixels.at(48, 48)[3], 0, "NoData 仍透明");

    // 色带切换为红蓝：同拉伸下值 0 → 红、值 128/255 → 蓝
    let recolored = layer.clone().with_style(
        RasterStyle::new(RasterDataType::UInt8, ramp_red_blue())
            .with_stretch(Stretch::linear(0.0, 128.0).expect("拉伸")),
    );
    let (pixels, stats5) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&recolored),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats5.uploads, 0);
    assert_eq!(stats5.lut_updates, stats4.lut_updates + 1);
    assert_pixel(pixels.at(15, 15), [255, 0, 0, 255], "值 0 → 红");
    assert_pixel(pixels.at(48, 16), [0, 0, 255, 255], "值 255 → 蓝");
    assert_pixel(pixels.at(16, 48), [0, 0, 255, 255], "值 128 → 蓝");

    // 过滤方式切换：重建采样器/绑定组，不重传、不重写 LUT
    let nearest = recolored.clone().with_style(
        RasterStyle::new(RasterDataType::UInt8, ramp_red_blue())
            .with_stretch(Stretch::linear(0.0, 128.0).expect("拉伸"))
            .with_filter(RasterFilter::Nearest),
    );
    let (pixels, stats6) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&nearest),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats6.uploads, 0);
    assert_eq!(stats6.lut_updates, stats5.lut_updates);
    assert_pixel(
        pixels.at(48, 16),
        [0, 0, 255, 255],
        "最近邻过滤下值 255 → 蓝",
    );
}

#[test]
fn gpu_rgb_band_combination_passthrough() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过栅格 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut renderer = RasterRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let mut manager = RasterManager::new(
        RasterConfig::new()
            .with_prefetch_tiles(0)
            .with_max_uploads_per_frame(8),
    );
    // 2×2、3 波段：红/绿/蓝/混合
    let values = vec![
        255.0, 0.0, 0.0, 0.0, 255.0, 0.0, 0.0, 0.0, 255.0, 64.0, 128.0, 192.0,
    ];
    let source = Arc::new(MemorySource::single(2, 2, values).with_bands(3, RasterDataType::UInt8));
    let style = RasterStyle::new(RasterDataType::UInt8, ramp_black_white()).with_bands(
        BandCombination::Rgb {
            red: 0,
            green: 1,
            blue: 2,
        },
    );
    let layer = RasterLayer::new(7, "rgb", source).with_style(style);
    let camera = camera_at((1.0, 1.0), 32.0, 64.0, 64.0);
    let (pixels, stats) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats.uploads, 1);
    assert_pixel(pixels.at(16, 16), [255, 0, 0, 255], "像元 (0,0) 红");
    assert_pixel(pixels.at(48, 16), [0, 255, 0, 255], "像元 (1,0) 绿");
    assert_pixel(pixels.at(16, 48), [0, 0, 255, 255], "像元 (0,1) 蓝");
    assert_pixel(pixels.at(48, 48), [64, 128, 192, 255], "像元 (1,1) 混合");

    // 切换为单波段 1（绿通道）→ 失效瓦片并重传，经 LUT 灰度上色
    let single = layer.clone().with_style(
        RasterStyle::new(RasterDataType::UInt8, ramp_black_white())
            .with_bands(BandCombination::Single(1)),
    );
    let (pixels, stats2) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&single),
        &camera,
        64,
        64,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats2.uploads, 1, "波段组合变化需重新归一化并上传");
    assert_eq!(stats2.lut_updates, stats.lut_updates + 1);
    assert_pixel(pixels.at(16, 16), [0, 0, 0, 255], "绿通道 0 → 黑");
    assert_pixel(pixels.at(48, 16), [255, 255, 255, 255], "绿通道 255 → 白");
    assert_channel(pixels.at(16, 48), 0, 0, 8, "绿通道 0 → 黑");
    assert_channel(pixels.at(48, 48), 0, 128, 8, "绿通道 128 → 中灰");
}

#[test]
fn gpu_mipmap_chain_generation() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过栅格 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let renderer = RasterRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    // 4×4 棋盘格：黑(0)/白(255) 交替 → 每个 2×2 块平均 127.5
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            let value = if (x + y) % 2 == 0 { 0u8 } else { 255u8 };
            rgba.extend_from_slice(&[value, value, value, 255]);
        }
    }
    let image = TileImage {
        width: 4,
        height: 4,
        rgba,
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.raster.test.mip.encoder"),
    });
    let texture = renderer
        .create_tile_texture(&device, &queue, &mut encoder, &image)
        .expect("创建带 mip 链的瓦片纹理");
    assert_eq!(texture.mip_level_count(), 3, "4×4 → 2×2 → 1×1");
    let (mip1_buffer, mip1_row) = encode_readback(&device, &mut encoder, &texture, 1, 2, 2);
    let (mip2_buffer, mip2_row) = encode_readback(&device, &mut encoder, &texture, 2, 1, 1);
    queue.submit(Some(encoder.finish()));

    let mip1 = read_buffer(&device, &mip1_buffer, 2, 2, mip1_row);
    assert_eq!(mip1.len(), 4);
    for (index, pixel) in mip1.iter().enumerate() {
        assert_channel(*pixel, 0, 128, 2, &format!("mip1 像素 {index}"));
        assert_eq!(pixel[3], 255, "mip1 alpha 应保持 255");
    }
    let mip2 = read_buffer(&device, &mip2_buffer, 1, 1, mip2_row);
    assert_eq!(mip2.len(), 1);
    assert_channel(mip2[0], 0, 128, 2, "mip2 像素");

    // 1×1 图像只有 1 级 mip；非 2 的幂尺寸 mip 链长度为 floor(log2(max))+1
    let tiny = TileImage {
        width: 1,
        height: 1,
        rgba: vec![10, 20, 30, 255],
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.raster.test.mip.tiny"),
    });
    let tiny_texture = renderer
        .create_tile_texture(&device, &queue, &mut encoder, &tiny)
        .expect("1×1 纹理");
    assert_eq!(tiny_texture.mip_level_count(), 1);
    let odd = TileImage {
        width: 300,
        height: 5,
        rgba: vec![128; 300 * 5 * 4],
    };
    let odd_texture = renderer
        .create_tile_texture(&device, &queue, &mut encoder, &odd)
        .expect("非 2 的幂纹理");
    // floor(log2(300)) + 1 = 9
    assert_eq!(odd_texture.mip_level_count(), 9);
    queue.submit(Some(encoder.finish()));
}

#[test]
fn gpu_on_demand_tile_budget_levels_and_invalidation() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过栅格 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut renderer = RasterRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    // 1024×1024 渐变源 + 2 级概览（512、256）
    let source = Arc::new(gradient_source(1024, 1024).with_overview().with_overview());
    let layer = RasterLayer::new(3, "big", source).with_tile_size(256);
    let mut manager = RasterManager::new(
        RasterConfig::new()
            .with_prefetch_tiles(0)
            .with_max_uploads_per_frame(2),
    );

    // 512×512 视口、scale 1：视口世界范围 (256,256)-(768,768) → 2×2 = 4 个 256px 瓦片
    let camera = camera_at((512.0, 512.0), 1.0, 512.0, 512.0);
    let (_, stats1) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats1.per_layer[0].level, 0, "1:1 用基础层");
    assert_eq!(stats1.tiles, 4);
    assert_eq!(stats1.uploads, 2, "每帧上传预算 2");
    assert_eq!(stats1.ready, 2);
    assert_eq!(stats1.pending, 2);
    assert_eq!(stats1.drawn, 2);
    assert_eq!(stats1.draw_calls, 2);

    let (_, stats2) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats2.uploads, 2, "第二帧补齐剩余 2 个瓦片");
    assert_eq!(stats2.ready, 4);
    assert_eq!(stats2.pending, 0);
    assert_eq!(stats2.draw_calls, 4);
    assert_eq!(stats2.lut_updates, stats1.lut_updates, "样式未变不重写 LUT");

    let (_, stats3) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats3.uploads, 0, "瓦片全部命中 GPU 缓存");
    assert_eq!(stats3.draw_calls, 4);
    assert_eq!(stats3.gpu_tiles, 4);
    assert_eq!(stats3.cpu_cache_tiles, 4);

    // 缩小到 scale 0.25（need = 0.25）→ 选 256×256 概览层（level 2，单瓦片）
    let zoomed_out = camera_at((512.0, 512.0), 0.25, 512.0, 512.0);
    let (_, stats4) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &zoomed_out,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats4.per_layer[0].level, 2, "缩放到 0.25 选最粗概览层");
    assert_eq!(stats4.tiles, 1);
    assert_eq!(stats4.uploads, 1);
    assert_eq!(stats4.drawn, 1);

    // 更小 scale（0.1）仍取最粗层，瓦片已缓存 → 0 上传
    let tiny = camera_at((512.0, 512.0), 0.1, 512.0, 512.0);
    let (_, stats5) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &tiny,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats5.per_layer[0].level, 2);
    assert_eq!(stats5.uploads, 0);
    assert_eq!(stats5.drawn, 1);

    // 数据版本变化 → 失效该图层瓦片缓存并重传（LUT 也重建）
    let bumped = layer.clone().with_data_version(1);
    let (_, stats6) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&bumped),
        &tiny,
        512,
        512,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats6.uploads, 1, "数据版本变化需重新上传");
    assert_eq!(stats6.lut_updates, stats5.lut_updates + 1);
    assert_eq!(stats6.cpu_cache_tiles, 1, "该图层旧 CPU 缓存条目已移除");

    // 不可见图层：不加载、不绘制，但清屏仍生效
    let hidden = bumped.clone().with_visible(false);
    let (pixels, stats7) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&hidden),
        &camera,
        64,
        64,
        Some(wgpu::Color {
            r: 0.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        }),
    );
    assert_eq!(stats7.visible_layers, 0);
    assert_eq!(stats7.tiles, 0);
    assert_eq!(stats7.draw_calls, 0);
    assert_eq!(pixels.at(10, 10), [0, 0, 255, 255], "清屏颜色");

    // 空图层列表：仅清屏
    let (pixels, stats8) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        &[],
        &camera,
        8,
        8,
        Some(wgpu::Color {
            r: 0.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        }),
    );
    assert_eq!(stats8.layers, 0);
    assert_eq!(stats8.draw_calls, 0);
    assert_eq!(pixels.at(0, 0), [0, 255, 0, 255]);

    // 非法样式：波段越界 / 不透明度越界 / 瓦片边长非法 → 报错
    let bad_bands = layer.clone().with_style(
        RasterStyle::new(RasterDataType::UInt8, ramp_black_white())
            .with_bands(BandCombination::Single(3)),
    );
    assert!(bad_bands.validate().is_err());
    let bad_opacity = layer
        .clone()
        .with_style(RasterStyle::new(RasterDataType::UInt8, ramp_black_white()).with_opacity(1.5));
    assert!(bad_opacity.validate().is_err());
    assert!(layer.clone().with_tile_size(0).validate().is_err());
    assert!(layer.clone().with_tile_size(8192).validate().is_err());

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.raster.test.err-target"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let err = manager
        .render_frame(
            &mut renderer,
            &device,
            &queue,
            &mut encoder,
            &view,
            (8, 8),
            Some(wgpu::Color::TRANSPARENT),
            std::slice::from_ref(&bad_opacity),
            &camera,
        )
        .expect_err("不透明度越界应报错");
    assert!(matches!(err, HgisError::InvalidInput(_)), "实际错误: {err}");
}

#[test]
fn gpu_gpu_budget_eviction_keeps_current_frame_tiles() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过栅格 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut renderer = RasterRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let source = Arc::new(gradient_source(1024, 1024));
    let layer = RasterLayer::new(9, "evict", source).with_tile_size(256);
    // 256×256 瓦片 mip 链估算 349525 字节；预算 2 个瓦片
    let tile_bytes = (256usize * 256 * 4 * 4) / 3;
    let mut manager = RasterManager::new(
        RasterConfig::new()
            .with_prefetch_tiles(0)
            .with_max_uploads_per_frame(4)
            .with_gpu_budget(tile_bytes * 2),
    );

    // 帧 1：视口 (128,128)-(384,384) → 瓦片 (0,0)(1,0)(0,1)(1,1)
    let camera_a = camera_at((256.0, 256.0), 1.0, 256.0, 256.0);
    let (_, stats1) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera_a,
        256,
        256,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats1.uploads, 4);
    assert_eq!(stats1.gpu_tiles, 4);
    assert_eq!(stats1.gpu_bytes, tile_bytes * 4);

    // 帧 2：视口 (640,640)-(896,896) → 4 个新瓦片；上一帧瓦片本帧未用 → 全部淘汰
    let camera_b = camera_at((768.0, 768.0), 1.0, 256.0, 256.0);
    let (_, stats2) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera_b,
        256,
        256,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats2.uploads, 4);
    assert_eq!(stats2.drawn, 4);
    assert_eq!(stats2.gpu_tiles, 4, "本帧瓦片受保护，仅淘汰旧帧瓦片");
    assert_eq!(stats2.gpu_bytes, tile_bytes * 4);

    // 帧 3：视口 (768,768)-(1024,1024) → 仅瓦片 (3,3)（帧 2 已加载）；其余 3 个瓦片被淘汰
    let camera_c = camera_at((896.0, 896.0), 1.0, 256.0, 256.0);
    let (_, stats3) = render_pixels(
        &device,
        &queue,
        &mut renderer,
        &mut manager,
        std::slice::from_ref(&layer),
        &camera_c,
        256,
        256,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats3.tiles, 1);
    assert_eq!(stats3.uploads, 0);
    assert_eq!(stats3.drawn, 1);
    assert_eq!(
        stats3.gpu_tiles, 2,
        "LRU 淘汰至预算内：保留本帧瓦片 + 1 枚最近旧瓦片"
    );
    assert_eq!(stats3.gpu_bytes, tile_bytes * 2);
    assert!(
        stats3.gpu_bytes <= manager.config().gpu_budget,
        "淘汰后应在预算内"
    );
    // CPU 缓存保留全部 8 个已解码瓦片（预算充足）
    assert_eq!(stats3.cpu_cache_tiles, 8);
}
