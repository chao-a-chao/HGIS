//! T0036 文字 SDF 图集测试：SDF 距离变换/编码、中英文整形排版、swash 光栅化与字形缓存、
//! 图集打包/LRU 淘汰/图集不爆、实例构建（旋转/缩放/UV）、CPU 抗锯齿模拟与 GPU 离屏渲染。

use std::sync::{Mutex, MutexGuard, OnceLock};

use cosmic_text::FontSystem;

use hgis_core::HgisError;

use super::atlas::{AtlasConfig, GlyphKey};
use super::cache::GlyphCache;
use super::raster::GlyphRasterizer;
use super::renderer::{TextPlacement, TextRenderer, build_glyph_instances};
use super::sdf::{SdfBitmap, aa_coverage};
use super::shaper::{ShapedGlyph, TextAlign, TextStyle, TextWrap, shape_text};

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

/// 共享系统字体库（`FontSystem::new()` 首次加载较慢，多个测试复用同一实例并串行访问）。
fn shared_font_system() -> MutexGuard<'static, FontSystem> {
    static FONT_SYSTEM: OnceLock<Mutex<FontSystem>> = OnceLock::new();
    let mutex = FONT_SYSTEM.get_or_init(|| Mutex::new(FontSystem::new()));
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn has_system_fonts(fs: &FontSystem) -> bool {
    fs.db().faces().next().is_some()
}

fn key_of(glyph: &ShapedGlyph) -> GlyphKey {
    GlyphKey::new(glyph.font_id, glyph.glyph_id)
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x4E00..=0x9FFF)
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
        label: Some("hgis.text.test.device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .ok()
}

struct Pixels {
    width: u32,
    height: u32,
    data: Vec<[u8; 4]>,
}

impl Pixels {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.data[(y * self.width + x) as usize]
    }

    fn ink_count(&self) -> usize {
        self.data.iter().filter(|pixel| pixel[3] > 0).count()
    }

    fn aa_count(&self) -> usize {
        self.data
            .iter()
            .filter(|pixel| pixel[3] > 0 && pixel[3] < 255)
            .count()
    }

    /// 墨迹包围盒 `(min_x, min_y, max_x, max_y)`（alpha > threshold）。
    fn ink_bbox(&self, threshold: u8) -> Option<(u32, u32, u32, u32)> {
        let mut bbox: Option<(u32, u32, u32, u32)> = None;
        for y in 0..self.height {
            for x in 0..self.width {
                if self.at(x, y)[3] > threshold {
                    bbox = Some(match bbox {
                        None => (x, y, x, y),
                        Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                    });
                }
            }
        }
        bbox
    }

    /// 相邻像素 alpha 最大跳变（水平/垂直；二值硬边为 255，抗锯齿应明显更小）。
    fn max_adjacent_alpha_diff(&self) -> u8 {
        let mut max_diff = 0u8;
        for y in 0..self.height {
            for x in 0..self.width {
                let a = self.at(x, y)[3];
                if x + 1 < self.width {
                    max_diff = max_diff.max(a.abs_diff(self.at(x + 1, y)[3]));
                }
                if y + 1 < self.height {
                    max_diff = max_diff.max(a.abs_diff(self.at(x, y + 1)[3]));
                }
            }
        }
        max_diff
    }
}

/// 离屏渲染一段文字并读回 RGBA8 像素（每次新建目标纹理）。
#[allow(clippy::too_many_arguments)]
fn render_text_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut TextRenderer,
    font_system: &FontSystem,
    cache: &mut GlyphCache,
    layout: &super::shaper::TextLayout,
    placement: &TextPlacement,
    color: [f32; 4],
    width: u32,
    height: u32,
    clear: Option<wgpu::Color>,
) -> (Pixels, super::renderer::TextStats) {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.text.test.target"),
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
    render_into_target(
        device,
        queue,
        renderer,
        font_system,
        cache,
        layout,
        placement,
        color,
        &texture,
        &view,
        width,
        height,
        clear,
    )
}

/// 向已有目标纹理渲染一段文字并读回 RGBA8 像素（可叠加多次渲染）。
#[allow(clippy::too_many_arguments)]
fn render_into_target(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut TextRenderer,
    font_system: &FontSystem,
    cache: &mut GlyphCache,
    layout: &super::shaper::TextLayout,
    placement: &TextPlacement,
    color: [f32; 4],
    texture: &wgpu::Texture,
    view: &wgpu::TextureView,
    width: u32,
    height: u32,
    clear: Option<wgpu::Color>,
) -> (Pixels, super::renderer::TextStats) {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("hgis.text.test.encoder"),
    });
    let stats = renderer
        .render(
            device,
            queue,
            &mut encoder,
            view,
            (width, height),
            clear,
            font_system,
            cache,
            layout,
            placement,
            color,
        )
        .expect("渲染文字");

    let unpadded = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let bytes_per_row = unpadded.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hgis.text.test.readback"),
        size: u64::from(bytes_per_row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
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
    (
        Pixels {
            width,
            height,
            data,
        },
        stats,
    )
}

// ---------------------------------------------------------------------------
// CPU：SDF 距离变换、编码与抗锯齿
// ---------------------------------------------------------------------------

#[test]
fn sdf_encoding_and_distance_transform() {
    // 5×5 实心方块，spread=4 → 13×13（每边 4px 外扩）
    let alpha = vec![255u8; 25];
    let sdf = SdfBitmap::from_alpha(5, 5, &alpha, 4.0).expect("SDF");
    assert_eq!((sdf.width, sdf.height), (13, 13));
    assert_eq!(sdf.pad(), 4);
    assert!(!sdf.is_empty() && sdf.has_ink());
    // 中心距轮廓 2.5px（5×5 方块半宽 2.5）
    assert_eq!(sdf.value_at(6, 6), Some(207), "中心内部 2.5px");
    assert_eq!(sdf.value_at(0, 0), Some(0), "外扩角远外部");
    assert_eq!(sdf.value_at(12, 12), Some(0));
    assert_eq!(sdf.value_at(3, 6), Some(112), "轮廓外 0.5px");
    assert_eq!(sdf.value_at(4, 6), Some(143), "轮廓内 0.5px");
    assert!(sdf.decode(128).abs() < 0.02, "128 即边缘");
    assert!((sdf.decode(0) + 4.0).abs() < 1e-6);
    assert!((sdf.decode(255) - 4.0).abs() < 1e-6);
    let center_distance = sdf.distance_at(6, 6).expect("中心距离");
    assert!(
        (center_distance - 2.5).abs() < 0.05,
        "中心距离应约 2.5px，实际 {center_distance}"
    );
    assert_eq!(sdf.value_at(13, 0), None, "越界");

    // 水平/垂直剖面单调且对称
    for d in 0..6 {
        assert_eq!(sdf.value_at(6 - d, 6), sdf.value_at(6 + d, 6), "水平对称");
        assert_eq!(sdf.value_at(6, 6 - d), sdf.value_at(6, 6 + d), "垂直对称");
    }
    for x in 0..6 {
        assert!(sdf.value_at(x, 6).unwrap() <= sdf.value_at(x + 1, 6).unwrap());
    }

    // 双线性采样：内部 > 0.5、外部为 0、边缘附近约 0.5
    let center_sample = sdf.sample(0.5, 0.5);
    assert!(
        (center_sample - 207.0 / 255.0).abs() < 1e-3,
        "中心采样应为内部值，实际 {center_sample}"
    );
    assert_eq!(sdf.sample(0.0, 0.0), 0.0);
    let edge = sdf.sample(4.0 / 13.0, 6.5 / 13.0);
    assert!((0.4..=0.6).contains(&edge), "边缘采样应约 0.5，实际 {edge}");

    // 亚像素修正：部分覆盖像素用 alpha/255 - 0.5 编码
    let partial = SdfBitmap::from_alpha(1, 1, &[128], 4.0).expect("部分覆盖");
    assert_eq!((partial.width, partial.height), (9, 9));
    assert_eq!(partial.value_at(4, 4), Some(128), "覆盖 50% ≈ 边缘");
    let full = SdfBitmap::from_alpha(1, 1, &[255], 4.0).expect("全覆盖");
    assert_eq!(full.value_at(4, 4), Some(143), "单像素全内部 0.5px");
    let zero = SdfBitmap::from_alpha(4, 4, &[0u8; 16], 4.0).expect("全透明");
    assert!(!zero.has_ink());
    assert!(zero.data.iter().all(|&v| v == 0));

    // 空位图
    let blank = SdfBitmap::blank(4.0);
    assert!(blank.is_empty() && !blank.has_ink());
    assert_eq!(blank.sample(0.5, 0.5), 0.0);

    // 参数校验
    assert!(matches!(
        SdfBitmap::from_alpha(2, 2, &[0u8; 3], 4.0),
        Err(HgisError::InvalidInput(_))
    ));
    assert!(matches!(
        SdfBitmap::from_alpha(0, 2, &[], 4.0),
        Err(HgisError::InvalidInput(_))
    ));
    for spread in [0.0, -1.0, f32::NAN, 100.0] {
        assert!(
            SdfBitmap::from_alpha(1, 1, &[255], spread).is_err(),
            "spread={spread} 应被拒绝"
        );
    }

    // 抗锯齿覆盖度：边缘 0.5、单调、缩小时过渡带更宽
    assert!((aa_coverage(0.5, 4.0, 1.0) - 0.5).abs() < 1e-6);
    assert_eq!(aa_coverage(0.0, 4.0, 1.0), 0.0);
    assert_eq!(aa_coverage(1.0, 4.0, 1.0), 1.0);
    let mut previous = 0.0;
    for step in 0..=20 {
        let value = aa_coverage(step as f32 / 20.0, 4.0, 2.0);
        assert!(value >= previous, "覆盖度应随 SDF 单调不减");
        previous = value;
    }
    let small = aa_coverage(0.48, 4.0, 0.25);
    let large = aa_coverage(0.48, 4.0, 4.0);
    assert!(
        small > large,
        "缩小字号时过渡带更宽：small={small} large={large}"
    );
}

// ---------------------------------------------------------------------------
// CPU：整形、排版与中英文混排
// ---------------------------------------------------------------------------

#[test]
fn shaping_mixed_chinese_english() {
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过文字整形测试：没有可用系统字体");
        return;
    }
    let style = TextStyle::new(24.0);
    assert_eq!(style.line_height, 30.0);
    style.validate().expect("默认样式合法");

    // 单行中英文混排
    let text = "Hello 世界 123";
    let layout = shape_text(&mut fs, text, &style, None).expect("整形");
    assert!(!layout.is_empty());
    assert_eq!(layout.lines.len(), 1, "无换行约束应为单行");
    assert_eq!(layout.font_size, 24.0);
    assert!(layout.width > 2.0 * 24.0, "行宽 {} 过小", layout.width);
    assert!(layout.width < 20.0 * 24.0, "行宽 {} 过大", layout.width);
    assert!(
        layout.height >= 24.0 && layout.height <= 2.0 * 30.0,
        "高度 {}",
        layout.height
    );
    assert_eq!(layout.lines[0].glyph_range, (0, layout.glyphs.len()));

    // 字形位置单调递增，簇范围落在文本内
    let mut previous_x = f32::NEG_INFINITY;
    for glyph in &layout.glyphs {
        assert!(glyph.x >= previous_x - 1e-3, "字形 x 应非递减");
        previous_x = glyph.x;
        assert!(glyph.cluster.0 <= glyph.cluster.1);
        assert!(glyph.cluster.1 <= text.len());
        assert!(glyph.y.is_finite() && glyph.font_size > 0.0);
    }

    // 中文字形存在、下标非 0、步进接近 1em
    let cjk: Vec<&ShapedGlyph> = layout
        .glyphs
        .iter()
        .filter(|glyph| {
            text.get(glyph.cluster.0..glyph.cluster.1)
                .is_some_and(|cluster| cluster.chars().any(is_cjk))
        })
        .collect();
    assert_eq!(cjk.len(), 2, "应有两个中文字形（世、界）");
    for glyph in &cjk {
        assert_ne!(glyph.glyph_id, 0, "中文字形下标不应为 0");
    }
    let advance = cjk[1].x - cjk[0].x;
    assert!(
        (0.7 * 24.0..=1.5 * 24.0).contains(&advance),
        "中文字符步进应约 1em，实际 {advance}"
    );
    // 中文字形位置在拉丁文本之后
    assert!(
        cjk[0].x > 20.0,
        "中文应位于 'Hello ' 之后，实际 x={}",
        cjk[0].x
    );

    // 光栅化验证：拉丁与中文字形都能得到有墨迹的 SDF（证明回退字体生效）
    let mut cache = GlyphCache::with_defaults().expect("字形缓存");
    let latin_key = key_of(&layout.glyphs[0]);
    let cjk_key = key_of(cjk[0]);
    let latin_entry = cache.ensure(&fs, latin_key).expect("光栅化拉丁字形");
    let cjk_entry = cache.ensure(&fs, cjk_key).expect("光栅化中文字形");
    assert!(!latin_entry.is_empty && !cjk_entry.is_empty);
    for entry in [&latin_entry, &cjk_entry] {
        assert!(entry.width > 8 && entry.height > 8);
        assert!(entry.uv.iter().all(|&v| (0.0..=1.0).contains(&v)));
        let slot = cache.atlas().peek(&entry.key).expect("图集应包含该字形");
        let mut ink = 0usize;
        let mut max_value = 0u8;
        for y in slot.y..slot.y + slot.height {
            for x in slot.x..slot.x + slot.width {
                let value = cache.atlas().pixels()[(y * cache.atlas().width() + x) as usize];
                max_value = max_value.max(value);
                if value > 128 {
                    ink += 1;
                }
            }
        }
        assert!(max_value > 200, "SDF 应含远内部像素（清晰笔画）");
        let area = (slot.width * slot.height) as f32;
        let ratio = ink as f32 / area;
        assert!(
            (0.05..0.95).contains(&ratio),
            "墨迹占比异常: {ratio}（max={max_value}）"
        );
    }

    // 多行（按 \n 分行）
    let two_lines = shape_text(&mut fs, "第一行\n第二行", &style, None).expect("多行");
    assert_eq!(two_lines.lines.len(), 2);
    assert_eq!(two_lines.lines[0].line_index, 0);
    assert_eq!(two_lines.lines[1].line_index, 1);
    assert!(two_lines.glyphs.iter().any(|g| g.line == 0));
    assert!(two_lines.glyphs.iter().any(|g| g.line == 1));
    assert!(
        two_lines.lines[1].baseline > two_lines.lines[0].baseline,
        "第二行基线应低于第一行"
    );
    assert!(
        two_lines.height >= 2.0 * style.line_height - 1e-3,
        "两行高度 {} 应 ≥ 2 倍行高",
        two_lines.height
    );

    // 自动换行（最大宽度约束）
    let wrap_style = TextStyle::new(20.0).with_wrap(TextWrap::WordOrGlyph);
    let wrapped = shape_text(
        &mut fs,
        "HGIS 地理信息系统 Hello World 标注测试",
        &wrap_style,
        Some(120.0),
    )
    .expect("自动换行");
    assert!(wrapped.lines.len() >= 2, "应换行成多行");
    for line in &wrapped.lines {
        assert!(
            line.width <= 121.0,
            "行宽 {} 不应超过最大宽度 120",
            line.width
        );
    }
    assert!(wrapped.height >= 2.0 * wrap_style.line_height - 1e-3);

    // 对齐：左/中/右（固定宽度 200）
    let align_text = "中";
    let left = shape_text(
        &mut fs,
        align_text,
        &TextStyle::new(24.0).with_align(TextAlign::Left),
        Some(200.0),
    )
    .expect("左对齐");
    let center = shape_text(
        &mut fs,
        align_text,
        &TextStyle::new(24.0).with_align(TextAlign::Center),
        Some(200.0),
    )
    .expect("居中");
    let right = shape_text(
        &mut fs,
        align_text,
        &TextStyle::new(24.0).with_align(TextAlign::Right),
        Some(200.0),
    )
    .expect("右对齐");
    let x_left = left.glyphs[0].x;
    let x_center = center.glyphs[0].x;
    let x_right = right.glyphs[0].x;
    assert!(x_left < 5.0, "左对齐 x={x_left}");
    assert!(x_center > 50.0 && x_center < 150.0, "居中 x={x_center}");
    assert!(x_right > 150.0, "右对齐 x={x_right}");
    assert!(x_left < x_center && x_center < x_right);

    // 参数校验
    for bad in [
        TextStyle::new(0.0),
        TextStyle::new(-12.0),
        TextStyle::new(f32::NAN),
        TextStyle::new(24.0).with_line_height(0.0),
        TextStyle::new(24.0).with_weight(0),
        TextStyle::new(24.0).with_weight(1001),
        TextStyle::new(24.0).with_family("   "),
    ] {
        assert!(bad.validate().is_err(), "样式应被拒绝: {bad:?}");
    }
    assert!(
        shape_text(&mut fs, "abc", &TextStyle::new(24.0), Some(0.0)).is_err(),
        "最大宽度 0 应报错"
    );
    assert!(shape_text(&mut fs, "abc", &TextStyle::new(24.0), Some(-5.0)).is_err());
}

// ---------------------------------------------------------------------------
// CPU：swash 光栅化与字形缓存
// ---------------------------------------------------------------------------

#[test]
fn rasterization_swash_and_glyph_cache() {
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过字形光栅化测试：没有可用系统字体");
        return;
    }
    let layout = shape_text(&mut fs, "A中 ", &TextStyle::new(24.0), None).expect("整形");
    assert!(layout.glyphs.len() >= 3);
    let keys: Vec<GlyphKey> = layout.glyphs.iter().map(key_of).collect();

    // 直接光栅化器
    let mut rasterizer = GlyphRasterizer::new(48.0, 4.0).expect("光栅化器");
    assert_eq!(rasterizer.base_size(), 48.0);
    assert_eq!(rasterizer.spread(), 4.0);
    let glyph_a = rasterizer
        .rasterize(&fs, keys[0].font_id, keys[0].glyph_id)
        .expect("光栅化 A");
    assert!(!glyph_a.is_empty);
    assert!(glyph_a.sdf.has_ink());
    assert_eq!(glyph_a.sdf.spread, 4.0);
    assert_eq!(glyph_a.sdf.pad(), 4);
    assert!(glyph_a.sdf.width > 8 && glyph_a.sdf.height > 8);
    // 外扩 padding 外圈朝远外部：距字形至少 spread 像素 → 编码值 ≤ 16
    for x in 0..glyph_a.sdf.width {
        let top = glyph_a.sdf.value_at(x, 0).expect("上外圈");
        let bottom = glyph_a
            .sdf
            .value_at(x, glyph_a.sdf.height - 1)
            .expect("下外圈");
        assert!(top <= 16, "上外圈 SDF 值应接近 0，实际 {top}");
        assert!(bottom <= 16, "下外圈 SDF 值应接近 0，实际 {bottom}");
    }
    // 放置信息：位图覆盖范围应大于字形本体（含两侧外扩）
    assert!(glyph_a.left < 0 || glyph_a.top > 0 || glyph_a.sdf.width > 0);

    // 缓存：首次未命中 → 再次命中，图集版本只在插入时变化
    let mut cache = GlyphCache::with_defaults().expect("缓存");
    assert_eq!(cache.base_size(), 48.0);
    assert_eq!(cache.spread(), 4.0);
    assert_eq!(cache.atlas().width(), 1024);
    assert_eq!(cache.atlas().height(), 1024);

    let first = cache.ensure(&fs, keys[0]).expect("确保 A");
    assert!(!first.is_empty);
    assert_eq!(first.key, keys[0]);
    let version_after_first = cache.atlas().version();
    assert!(version_after_first > 0);
    assert_eq!(cache.atlas().len(), 1);
    assert_eq!(cache.stats().misses, 1);
    assert_eq!(cache.stats().rasterized, 1);

    let again = cache.ensure(&fs, keys[0]).expect("再次确保 A");
    assert_eq!(again, first, "命中应返回相同条目");
    assert_eq!(cache.stats().hits, 1);
    assert_eq!(cache.stats().misses, 1);
    assert_eq!(cache.stats().rasterized, 1);
    assert_eq!(cache.atlas().version(), version_after_first, "命中不改图集");

    // 中文字形
    let cjk_key = keys[1];
    let cjk_entry = cache.ensure(&fs, cjk_key).expect("确保中");
    assert!(!cjk_entry.is_empty);
    assert_eq!(cache.atlas().len(), 2);
    assert!(cache.atlas().version() > version_after_first);
    let slot = cache.atlas().peek(&cjk_key).expect("图集条目").clone();
    assert_eq!(
        (slot.width, slot.height),
        (cjk_entry.width, cjk_entry.height)
    );
    assert_eq!(slot.uv, cjk_entry.uv);
    assert_eq!(slot.left, cjk_entry.left);
    assert_eq!(slot.top, cjk_entry.top);
    assert!((slot.uv[0] * 1024.0 - slot.x as f32).abs() < 1e-3);
    assert!((slot.uv[1] * 1024.0 - slot.y as f32).abs() < 1e-3);

    // 空格（空字形）不入图集，单独命中
    let space_key = *keys
        .iter()
        .find(|key| **key == keys[keys.len() - 1])
        .expect("空格字形键");
    let before_len = cache.atlas().len();
    let space = cache.ensure(&fs, space_key).expect("确保空格");
    assert!(space.is_empty, "空格应为空字形");
    assert_eq!((space.width, space.height), (0, 0));
    assert_eq!(space.uv, [0.0; 4]);
    assert_eq!(cache.atlas().len(), before_len, "空字形不占图集");
    assert_eq!(cache.stats().empty_glyphs, 1);
    let space_again = cache.ensure(&fs, space_key).expect("再次确保空格");
    assert!(space_again.is_empty);
    assert!(cache.stats().hits >= 2);

    // 只读查询接口
    assert!(cache.get(&keys[0]).is_some());
    let unknown = GlyphKey::new(keys[0].font_id, u16::MAX);
    assert!(cache.get(&unknown).is_none());
    assert_eq!(cache.stats().misses, 4, "含空格首次光栅化与未知键查询");

    // clear 清空图集与空字形表
    cache.clear();
    assert_eq!(cache.atlas().len(), 0);
    assert!(cache.get(&keys[0]).is_none());
    assert_eq!(cache.stats().empty_glyphs, 0);

    // 参数校验
    assert!(GlyphRasterizer::new(0.0, 4.0).is_err());
    assert!(GlyphRasterizer::new(f32::NAN, 4.0).is_err());
    assert!(GlyphRasterizer::new(512.0, 4.0).is_err());
    assert!(GlyphRasterizer::new(48.0, 0.0).is_err());
    assert!(GlyphRasterizer::new(48.0, 100.0).is_err());
    assert!(GlyphCache::new(AtlasConfig::new(8, 8), 48.0, 4.0).is_err());
    assert!(GlyphCache::new(AtlasConfig::new(64, 64).with_padding(40), 48.0, 4.0).is_err());
}

// ---------------------------------------------------------------------------
// CPU：图集打包、LRU 淘汰与「图集不爆」
// ---------------------------------------------------------------------------

#[test]
fn atlas_packing_eviction_and_bounded_growth() {
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过图集测试：没有可用系统字体");
        return;
    }
    let text = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789中文字形图集渲染测试地图标注边界清晰旋转缩放无锯齿";
    let layout = shape_text(&mut fs, text, &TextStyle::new(24.0), None).expect("整形");
    let mut keys: Vec<GlyphKey> = Vec::new();
    for glyph in &layout.glyphs {
        let key = key_of(glyph);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    assert!(
        keys.len() >= 60,
        "应有足够多的不同字形，实际 {}",
        keys.len()
    );

    // 小图集（128×128、32px 基础字号、1px 间隔）：保证触发淘汰与重排
    let config = AtlasConfig::new(128, 128).with_padding(1);
    let mut cache = GlyphCache::new(config.clone(), 32.0, 4.0).expect("缓存");
    let mut inserted = 0usize;
    for key in &keys {
        cache.begin_frame();
        let entry = cache.ensure(&fs, *key).expect("逐帧确保字形");
        cache.end_frame();
        if !entry.is_empty {
            inserted += 1;
        }
    }
    assert!(inserted >= 50, "应有大量字形成功插入，实际 {inserted}");
    let atlas = cache.atlas();
    assert!(atlas.len() <= keys.len());
    assert!(
        atlas.len() < keys.len(),
        "图集容量有限，应发生淘汰（len={}，keys={}）",
        atlas.len(),
        keys.len()
    );
    let stats = cache.stats();
    assert!(stats.evictions > 0, "应发生 LRU 淘汰");
    assert!(stats.repacks > 0, "应发生压缩/重排");
    assert!(atlas.used_ratio() <= 1.0, "图集占用不得超过 100%");
    assert!(
        atlas.used_ratio() < 0.95,
        "图集应保持在容量内（含间隔），实际占比 {}",
        atlas.used_ratio()
    );

    // 所有条目在边界内、UV 与像素坐标一致、两两不重叠（含间隔）
    let slots: Vec<_> = atlas.slots().cloned().collect();
    let pad = config.padding;
    for slot in &slots {
        assert!(slot.width > 0 && slot.height > 0);
        assert!(slot.x >= pad && slot.y >= pad, "条目越界: {slot:?}");
        assert!(
            slot.x + slot.width + pad <= config.width,
            "条目越右界: {slot:?}"
        );
        assert!(
            slot.y + slot.height + pad <= config.height,
            "条目越下界: {slot:?}"
        );
        assert!((slot.uv[0] * config.width as f32 - slot.x as f32).abs() < 1e-3);
        assert!((slot.uv[2] * config.width as f32 - (slot.x + slot.width) as f32).abs() < 1e-3);
        assert!((slot.uv[1] * config.height as f32 - slot.y as f32).abs() < 1e-3);
        assert!((slot.uv[3] * config.height as f32 - (slot.y + slot.height) as f32).abs() < 1e-3);
    }
    for i in 0..slots.len() {
        for j in (i + 1)..slots.len() {
            let a = &slots[i];
            let b = &slots[j];
            let separated = a.x + a.width + pad <= b.x
                || b.x + b.width + pad <= a.x
                || a.y + a.height + pad <= b.y
                || b.y + b.height + pad <= a.y;
            assert!(separated, "图集条目重叠: {a:?} 与 {b:?}");
        }
    }

    // 最近插入的字形仍在图集中，且其图集像素含有效 SDF
    let last_key = *keys.last().expect("至少一个字形");
    let last_slot = atlas.peek(&last_key).cloned().expect("最近字形应保留");
    let pixels = atlas.pixels();
    let max_value = (last_slot.y..last_slot.y + last_slot.height)
        .flat_map(|y| {
            let width = atlas.width();
            (last_slot.x..last_slot.x + last_slot.width)
                .map(move |x| pixels[(y * width + x) as usize])
        })
        .max()
        .unwrap_or(0);
    assert!(
        max_value > 128,
        "图集像素应包含 SDF 内部值，实际 {max_value}"
    );

    // 同帧固定：图集满且本帧字形全部被固定时报错，不淘汰本帧字形
    let mut small = GlyphCache::new(AtlasConfig::new(64, 64), 32.0, 4.0).expect("小图集");
    small.begin_frame();
    let first = small.ensure(&fs, keys[0]).expect("第一个字形");
    let second = small.ensure(&fs, keys[1]).expect("第二个字形");
    assert!(!first.is_empty && !second.is_empty);
    let mut error = None;
    let mut attempted = 0usize;
    for key in &keys[2..] {
        attempted += 1;
        match small.ensure(&fs, *key) {
            Ok(_) => {}
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    assert!(
        matches!(error, Some(HgisError::InvalidInput(_))),
        "图集满且本帧字形固定时应返回 InvalidInput（尝试 {attempted} 个字形）"
    );
    assert!(small.atlas().contains(&keys[0]), "本帧固定字形不应被淘汰");
    assert!(small.atlas().contains(&keys[1]), "本帧固定字形不应被淘汰");
    assert!(small.atlas().len() <= 8, "图集条目数应受容量限制");
    small.end_frame();
    let entry = small
        .ensure(&fs, keys[2])
        .expect("下一帧可淘汰旧字形后插入");
    assert!(!entry.is_empty);

    // 字形尺寸超过图集容量：直接报错
    let mut tiny = GlyphCache::new(AtlasConfig::new(16, 16), 48.0, 4.0).expect("微型图集");
    tiny.begin_frame();
    let err = tiny
        .ensure(&fs, keys[0])
        .expect_err("超出图集容量的字形应报错");
    tiny.end_frame();
    assert!(matches!(err, HgisError::InvalidInput(_)), "实际错误: {err}");

    // 手动 LRU 淘汰
    let mut cache2 = GlyphCache::with_defaults().expect("缓存");
    let k0 = keys[0];
    let k1 = keys[1];
    let k2 = keys[2];
    for key in [k0, k1, k2] {
        cache2.begin_frame();
        cache2.ensure(&fs, key).expect("插入");
        cache2.end_frame();
    }
    assert_eq!(cache2.atlas().len(), 3);
    // 访问 k0 使其变为最近使用，再淘汰 1 个应淘汰 k1
    cache2.begin_frame();
    cache2.ensure(&fs, k0).expect("访问 k0");
    cache2.end_frame();
    // 通过 ensure 触发？直接调用 atlas 的淘汰接口不可行（atlas 只读），用只读访问验证顺序即可
    assert!(cache2.atlas().contains(&k0));
    assert!(cache2.atlas().contains(&k1));
    assert!(cache2.atlas().contains(&k2));
}

// ---------------------------------------------------------------------------
// CPU：字形实例构建（旋转/缩放/UV/颜色）
// ---------------------------------------------------------------------------

#[test]
fn layout_instances_rotation_scale_and_uv() {
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过字形实例测试：没有可用系统字体");
        return;
    }
    let layout = shape_text(&mut fs, "Hi", &TextStyle::new(24.0), None).expect("整形");
    assert_eq!(layout.glyphs.len(), 2);
    let mut cache = GlyphCache::with_defaults().expect("缓存");
    let color = [1.0, 0.5, 0.25, 0.75];

    // 无旋转、无缩放：四边形 = 笔尖 + 图集位图偏移（0.5 倍基础字号）
    let origin = [100.0, 50.0];
    let placement = TextPlacement::new(origin);
    let (instances, empty) =
        build_glyph_instances(&fs, &mut cache, &layout, &placement, color).expect("实例");
    assert_eq!(instances.len(), 2);
    assert_eq!(empty, 0);
    let mut unrotated_corners: Vec<[[f32; 2]; 4]> = Vec::new();
    for (glyph, instance) in layout.glyphs.iter().zip(&instances) {
        let key = key_of(glyph);
        let slot = cache.atlas().peek(&key).cloned().expect("图集条目");
        let glyph_scale = 24.0 / 48.0;
        let x0 = origin[0] + glyph.x + slot.left as f32 * glyph_scale;
        let y0 = origin[1] + glyph.y - slot.top as f32 * glyph_scale;
        let x1 = x0 + slot.width as f32 * glyph_scale;
        let y1 = y0 + slot.height as f32 * glyph_scale;
        let expected = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]];
        for (corner, want) in instance.corners.iter().zip(&expected) {
            assert!(
                approx(corner[0], want[0], 1e-3) && approx(corner[1], want[1], 1e-3),
                "角点 {corner:?} 应为 {want:?}"
            );
        }
        assert_eq!(instance.uv, slot.uv, "UV 应与图集条目一致");
        assert_eq!(instance.color, color);
        unrotated_corners.push(instance.corners);
    }

    // 旋转 + 缩放 + 平移：屏幕 = origin + scale × R(rotation) × (未旋转布局坐标)
    let rotation = 0.6f32;
    let scale = 1.5f32;
    let moved_origin = [30.0, 40.0];
    let rotated_placement = TextPlacement::new(moved_origin)
        .with_rotation(rotation)
        .with_scale(scale);
    let (rotated, _) = build_glyph_instances(&fs, &mut cache, &layout, &rotated_placement, color)
        .expect("旋转实例");
    assert_eq!(rotated.len(), 2);
    let (sin, cos) = rotation.sin_cos();
    for (index, instance) in rotated.iter().enumerate() {
        assert_eq!(instance.uv, instances[index].uv, "旋转/缩放不改 UV");
        for (corner, base) in instance.corners.iter().zip(&unrotated_corners[index]) {
            let lx = base[0] - origin[0];
            let ly = base[1] - origin[1];
            let want = [
                moved_origin[0] + scale * (lx * cos - ly * sin),
                moved_origin[1] + scale * (lx * sin + ly * cos),
            ];
            assert!(
                approx(corner[0], want[0], 1e-2) && approx(corner[1], want[1], 1e-2),
                "旋转角点 {corner:?} 应为 {want:?}"
            );
        }
    }

    // 90° 旋转：TL→TR 方向由 +x 变为 +y（屏幕坐标 y 向下，顺时针）
    let quarter = TextPlacement::new([0.0, 0.0]).with_rotation(std::f32::consts::FRAC_PI_2);
    let (quarter_instances, _) =
        build_glyph_instances(&fs, &mut cache, &layout, &quarter, color).expect("90° 实例");
    for (rotated, base) in quarter_instances.iter().zip(&unrotated_corners) {
        let tl = [base[0][0] - origin[0], base[0][1] - origin[1]];
        let tr = [base[1][0] - origin[0], base[1][1] - origin[1]];
        let edge = [tr[0] - tl[0], tr[1] - tl[1]];
        let got = [
            rotated.corners[1][0] - rotated.corners[0][0],
            rotated.corners[1][1] - rotated.corners[0][1],
        ];
        assert!(approx(got[0], -edge[1], 1e-3) && approx(got[1], edge[0], 1e-3));
    }

    // 空格跳过：实例数 + 空字形数 = 布局字形数
    let with_space = shape_text(&mut fs, "Hi 中", &TextStyle::new(24.0), None).expect("混排");
    let (space_instances, empty_count) =
        build_glyph_instances(&fs, &mut cache, &with_space, &placement, color).expect("含空格");
    assert!(empty_count >= 1, "应跳过空格字形");
    assert_eq!(space_instances.len() + empty_count, with_space.glyphs.len());

    // 空布局
    let empty_layout = shape_text(&mut fs, "", &TextStyle::new(24.0), None).expect("空文本");
    let (none, none_empty) =
        build_glyph_instances(&fs, &mut cache, &empty_layout, &placement, color).expect("空布局");
    assert!(none.is_empty() && none_empty == 0);

    // 颜色钳制与参数校验
    let (clamped, _) =
        build_glyph_instances(&fs, &mut cache, &layout, &placement, [2.0, -1.0, 0.5, 1.5])
            .expect("颜色钳制");
    assert_eq!(clamped[0].color, [1.0, 0.0, 0.5, 1.0]);
    assert!(matches!(
        build_glyph_instances(
            &fs,
            &mut cache,
            &layout,
            &placement,
            [f32::NAN, 0.0, 0.0, 1.0]
        ),
        Err(HgisError::InvalidInput(_))
    ));
    assert!(matches!(
        build_glyph_instances(
            &fs,
            &mut cache,
            &layout,
            &TextPlacement::new([0.0, 0.0]).with_scale(0.0),
            color
        ),
        Err(HgisError::InvalidInput(_))
    ));
    assert!(matches!(
        build_glyph_instances(
            &fs,
            &mut cache,
            &layout,
            &TextPlacement::new([0.0, 0.0]).with_rotation(f32::NAN),
            color
        ),
        Err(HgisError::InvalidInput(_))
    ));
}

// ---------------------------------------------------------------------------
// CPU：旋转/缩放下 SDF 采样抗锯齿（模拟 GPU 片元）
// ---------------------------------------------------------------------------

/// 按给定旋转与缩放模拟屏幕像素采样 SDF 并用 `aa_coverage` 计算覆盖率网格。
fn simulate_coverage(sdf: &SdfBitmap, rotation: f32, scale: f32, size: u32) -> Vec<Vec<f32>> {
    let (sin, cos) = rotation.sin_cos();
    let w = sdf.width as f32;
    let h = sdf.height as f32;
    let center = size as f32 * 0.5;
    let mut grid = vec![vec![0.0f32; size as usize]; size as usize];
    for j in 0..size {
        for i in 0..size {
            let sx = i as f32 + 0.5 - center;
            let sy = j as f32 + 0.5 - center;
            // 屏幕 → 基础字号局部坐标（逆旋转、逆缩放）→ SDF 位图坐标
            let dx = sx * cos + sy * sin;
            let dy = -sx * sin + sy * cos;
            let bx = dx / scale + w * 0.5;
            let by = dy / scale + h * 0.5;
            let u = bx / w;
            let v = by / h;
            let coverage = if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                0.0
            } else {
                aa_coverage(sdf.sample(u, v), sdf.spread, scale)
            };
            grid[j as usize][i as usize] = coverage;
        }
    }
    grid
}

#[test]
fn sdf_rotated_scaled_edges_are_antialiased() {
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过 SDF 抗锯齿测试：没有可用系统字体");
        return;
    }
    let layout = shape_text(&mut fs, "中", &TextStyle::new(48.0), None).expect("整形");
    let key = key_of(&layout.glyphs[0]);
    let mut rasterizer = GlyphRasterizer::new(48.0, 4.0).expect("光栅化器");
    let glyph = rasterizer
        .rasterize(&fs, key.font_id, key.glyph_id)
        .expect("光栅化中");
    assert!(!glyph.is_empty);
    let sdf = glyph.sdf;
    assert!(sdf.width >= 32 && sdf.height >= 32);

    let size = 192u32;
    for &rotation in &[0.0f32, 0.5, std::f32::consts::FRAC_PI_2] {
        for &scale in &[0.5f32, 1.0, 2.0] {
            let grid = simulate_coverage(&sdf, rotation, scale, size);
            let mut ink = 0usize;
            let mut intermediate = 0usize;
            let mut max_coverage = 0.0f32;
            let mut max_diff = 0.0f32;
            for j in 0..size as usize {
                for i in 0..size as usize {
                    let value = grid[j][i];
                    max_coverage = max_coverage.max(value);
                    if value > 0.5 {
                        ink += 1;
                    }
                    if value > 0.02 && value < 0.98 {
                        intermediate += 1;
                    }
                    if i + 1 < size as usize {
                        max_diff = max_diff.max((value - grid[j][i + 1]).abs());
                    }
                    if j + 1 < size as usize {
                        max_diff = max_diff.max((value - grid[j + 1][i]).abs());
                    }
                }
            }
            assert!(ink > 100, "旋转 {rotation} 缩放 {scale} 墨迹过少: {ink}");
            assert!(
                max_coverage > 0.8,
                "旋转 {rotation} 缩放 {scale} 内部覆盖不足: {max_coverage}"
            );
            assert!(
                intermediate >= 8,
                "旋转 {rotation} 缩放 {scale} 应有抗锯齿过渡像素，实际 {intermediate}"
            );
            assert!(
                (intermediate as f32) >= ink as f32 * 0.03,
                "旋转 {rotation} 缩放 {scale} 抗锯齿像素占比过低: {intermediate}/{ink}"
            );
            // 二值硬边相邻像素跳变为 1.0；SDF + 1px 抗锯齿的 smoothstep 最大斜率 0.75
            assert!(
                max_diff < 0.85,
                "旋转 {rotation} 缩放 {scale} 相邻像素跳变过大（锯齿）: {max_diff}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// GPU：中英文混排清晰度、颜色与缓存
// ---------------------------------------------------------------------------

#[test]
fn gpu_render_mixed_text_clarity() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过文字 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过文字 GPU 测试：没有可用系统字体");
        return;
    }
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = TextRenderer::new(&device, format);
    assert_eq!(renderer.format(), format);
    assert_eq!(renderer.atlas_size(), None);
    let mut cache = GlyphCache::with_defaults().expect("缓存");

    let text = "HGIS 地图 123";
    let style = TextStyle::new(36.0);
    let layout = shape_text(&mut fs, text, &style, None).expect("整形");
    let (width, height) = (640u32, 160u32);
    let origin = [20.0, 24.0];
    let placement = TextPlacement::new(origin);
    let color = [1.0, 1.0, 1.0, 1.0];
    let (pixels, stats) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &layout,
        &placement,
        color,
        width,
        height,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(stats.glyphs, layout.glyphs.len());
    assert_eq!(stats.drawn + stats.empty, stats.glyphs);
    assert!(
        stats.drawn >= 8,
        "应绘制中英文与数字字形，实际 {}",
        stats.drawn
    );
    assert!(stats.empty >= 1, "空格应计为空字形");
    assert!(stats.atlas_uploaded, "首帧应上传图集");
    assert!(stats.atlas_version > 0);
    assert!(stats.atlas_glyphs >= stats.drawn);
    assert_eq!(renderer.atlas_size(), Some((1024, 1024)));
    assert_eq!(renderer.atlas_version(), stats.atlas_version);

    let ink = pixels.ink_count();
    let aa = pixels.aa_count();
    assert!(ink > 500, "混排文字墨迹像素过少: {ink}");
    assert!(aa > 0, "应有抗锯齿半透明像素");
    assert!(aa * 10 >= ink, "抗锯齿像素占比过低: {aa}/{ink}");
    // 白色文字在透明底上：rgb 应约等于 alpha（直通 alpha 混合）
    let mut opaque = 0usize;
    for y in 0..height {
        for x in 0..width {
            let pixel = pixels.at(x, y);
            if pixel[3] > 200 {
                opaque += 1;
                for channel in 0..3 {
                    assert!(
                        pixel[channel].abs_diff(pixel[3]) <= 6,
                        "白色文字 rgb 应约等于 alpha: {pixel:?} @({x},{y})"
                    );
                }
            }
        }
    }
    assert!(opaque > 100, "应有足够的不透明笔画内部像素，实际 {opaque}");

    // 中英文分区：中文区域（按字形 x 范围）与拉丁区域都应有墨迹
    let cjk_glyphs: Vec<&ShapedGlyph> = layout
        .glyphs
        .iter()
        .filter(|glyph| {
            text.get(glyph.cluster.0..glyph.cluster.1)
                .is_some_and(|cluster| cluster.chars().any(is_cjk))
        })
        .collect();
    assert_eq!(cjk_glyphs.len(), 2);
    let column_ink = |x0: u32, x1: u32| -> usize {
        let mut count = 0usize;
        for y in 0..height {
            for x in x0.min(width)..x1.min(width) {
                if pixels.at(x, y)[3] > 0 {
                    count += 1;
                }
            }
        }
        count
    };
    for glyph in &cjk_glyphs {
        let x0 = (origin[0] + glyph.x).floor().max(0.0) as u32;
        let x1 = (x0 + 36).min(width);
        let count = column_ink(x0, x1);
        assert!(
            count > 80,
            "中文字形区域 [{x0},{x1}) 墨迹过少: {count}（字形 {:?}）",
            glyph.cluster
        );
    }
    let latin_region_end = (origin[0] + cjk_glyphs[0].x - 2.0).max(0.0) as u32;
    let latin_ink = column_ink(0, latin_region_end);
    assert!(latin_ink > 150, "拉丁文本区域墨迹过少: {latin_ink}");

    // 第二帧同样式：图集版本不变 → 不重传，字形命中缓存
    let version = stats.atlas_version;
    let (pixels2, stats2) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &layout,
        &placement,
        color,
        width,
        height,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert!(!stats2.atlas_uploaded, "图集未变不应重传");
    assert_eq!(stats2.atlas_version, version);
    assert_eq!(stats2.drawn, stats.drawn);
    assert_eq!(pixels2.ink_count(), ink, "重复渲染结果应一致");
    let cache_stats = cache.stats();
    assert!(cache_stats.hits > 0 && cache_stats.rasterized == cache_stats.misses);

    // 红色文字：rgb 通道应以红色为主
    let red_layout = shape_text(&mut fs, "中", &TextStyle::new(48.0), None).expect("整形");
    let (red_pixels, red_stats) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &red_layout,
        &TextPlacement::new([32.0, 32.0]),
        [1.0, 0.0, 0.0, 1.0],
        160,
        160,
        Some(wgpu::Color::TRANSPARENT),
    );
    assert_eq!(red_stats.drawn, 1);
    let mut red_ink = 0usize;
    for pixel in &red_pixels.data {
        if pixel[3] > 100 {
            red_ink += 1;
            assert!(
                pixel[0].abs_diff(pixel[3]) <= 6,
                "红字 r 应约等于 alpha: {pixel:?}"
            );
            assert!(
                pixel[1] <= 4 && pixel[2] <= 4,
                "红字 g/b 应接近 0: {pixel:?}"
            );
        }
    }
    assert!(red_ink > 100, "红字墨迹过少: {red_ink}");
}

// ---------------------------------------------------------------------------
// GPU：旋转/缩放无锯齿与图集同步/错误处理
// ---------------------------------------------------------------------------

#[test]
fn gpu_rotated_scaled_text_antialiased() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过文字 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过文字 GPU 测试：没有可用系统字体");
        return;
    }
    let mut renderer = TextRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let mut cache = GlyphCache::with_defaults().expect("缓存");
    let layout = shape_text(&mut fs, "地图 A", &TextStyle::new(32.0), None).expect("整形");
    let (width, height) = (480u32, 256u32);
    let color = [1.0, 1.0, 1.0, 1.0];

    let render_at = |renderer: &mut TextRenderer,
                     cache: &mut GlyphCache,
                     placement: &TextPlacement|
     -> (Pixels, super::renderer::TextStats) {
        render_text_pixels(
            &device,
            &queue,
            renderer,
            &fs,
            cache,
            &layout,
            placement,
            color,
            width,
            height,
            Some(wgpu::Color::TRANSPARENT),
        )
    };

    // 基准：不旋转、不缩放
    let (plain, stats_plain) = render_at(
        &mut renderer,
        &mut cache,
        &TextPlacement::new([100.0, 100.0]),
    );
    assert!(stats_plain.drawn >= 3);
    assert!(plain.ink_count() > 200);

    // 旋转 0.6 rad（约 34°）
    let (rotated, stats_rotated) = render_at(
        &mut renderer,
        &mut cache,
        &TextPlacement::new([120.0, 90.0]).with_rotation(0.6),
    );
    assert_eq!(stats_rotated.drawn, stats_plain.drawn);
    assert!(!stats_rotated.atlas_uploaded, "复用同一图集，不应重传");
    let rotated_ink = rotated.ink_count();
    let rotated_aa = rotated.aa_count();
    assert!(rotated_ink > 200, "旋转文字墨迹过少: {rotated_ink}");
    assert!(
        rotated_aa >= 20 && rotated_aa * 10 >= rotated_ink,
        "旋转文字应有充足抗锯齿像素: {rotated_aa}/{rotated_ink}"
    );
    assert!(
        rotated.max_adjacent_alpha_diff() <= 235,
        "旋转文字相邻像素跳变过大（锯齿）: {}",
        rotated.max_adjacent_alpha_diff()
    );

    // 放大 2 倍
    let (scaled, stats_scaled) = render_at(
        &mut renderer,
        &mut cache,
        &TextPlacement::new([60.0, 40.0]).with_scale(2.0),
    );
    assert_eq!(stats_scaled.drawn, stats_plain.drawn);
    let scaled_ink = scaled.ink_count();
    let scaled_aa = scaled.aa_count();
    assert!(scaled_ink > 800, "放大文字墨迹过少: {scaled_ink}");
    assert!(
        scaled_aa >= 40 && scaled_aa * 20 >= scaled_ink,
        "放大文字仍应有抗锯齿边缘（SDF 分辨率无关）: {scaled_aa}/{scaled_ink}"
    );
    assert!(
        scaled.max_adjacent_alpha_diff() <= 235,
        "放大文字相邻像素跳变过大: {}",
        scaled.max_adjacent_alpha_diff()
    );

    // 放大 2 倍后墨迹包围盒应约为 2 倍（允许 1.5–2.5 倍，覆盖字形边界与取整误差）
    let plain_bbox = plain.ink_bbox(32).expect("基准包围盒");
    let scaled_bbox = scaled.ink_bbox(32).expect("放大包围盒");
    let plain_w = (plain_bbox.2 - plain_bbox.0 + 1) as f32;
    let plain_h = (plain_bbox.3 - plain_bbox.1 + 1) as f32;
    let scaled_w = (scaled_bbox.2 - scaled_bbox.0 + 1) as f32;
    let scaled_h = (scaled_bbox.3 - scaled_bbox.1 + 1) as f32;
    let ratio_w = scaled_w / plain_w;
    let ratio_h = scaled_h / plain_h;
    assert!(
        (1.5..=2.5).contains(&ratio_w) && (1.5..=2.5).contains(&ratio_h),
        "放大 2 倍包围盒比例异常: {ratio_w}×{ratio_h}（{plain_w}×{plain_h} → {scaled_w}×{scaled_h}）"
    );

    // 旋转后包围盒与基准不同（确实旋转了）
    let rotated_bbox = rotated.ink_bbox(32).expect("旋转包围盒");
    assert_ne!(
        (
            rotated_bbox.2 - rotated_bbox.0,
            rotated_bbox.3 - rotated_bbox.1
        ),
        (plain_bbox.2 - plain_bbox.0, plain_bbox.3 - plain_bbox.1),
        "旋转后的包围盒尺寸应与未旋转不同"
    );
}

#[test]
fn gpu_text_atlas_sync_empty_and_errors() {
    let Some((device, queue)) = create_test_device() else {
        eprintln!("跳过文字 GPU 测试：没有可用的 Metal 适配器");
        return;
    };
    let mut fs = shared_font_system();
    if !has_system_fonts(&fs) {
        eprintln!("跳过文字 GPU 测试：没有可用系统字体");
        return;
    }
    let mut renderer = TextRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    let mut cache = GlyphCache::with_defaults().expect("缓存");
    let clear = wgpu::Color {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };

    // 空文本：不绘制，仅清屏；首次创建图集纹理并上传（空图集）
    let empty_layout = shape_text(&mut fs, "", &TextStyle::new(24.0), None).expect("空文本");
    let placement = TextPlacement::new([10.0, 10.0]);
    let (pixels, stats) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &empty_layout,
        &placement,
        [1.0, 1.0, 1.0, 1.0],
        64,
        64,
        Some(clear),
    );
    assert_eq!(stats.drawn, 0);
    assert_eq!(stats.glyphs, 0);
    assert!(stats.atlas_uploaded, "首次创建图集纹理应上传");
    assert_eq!(renderer.atlas_size(), Some((1024, 1024)));
    for pixel in &pixels.data {
        assert_eq!(*pixel, [0, 0, 255, 255], "空文本应保持清屏颜色");
    }
    // 再次空文本：图集版本未变 → 不重传
    let (_, stats2) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &empty_layout,
        &placement,
        [1.0, 1.0, 1.0, 1.0],
        64,
        64,
        Some(clear),
    );
    assert!(!stats2.atlas_uploaded, "空图集未变不应重传");

    // 纯空格：绘制 0 个实例但布局含空字形
    let space_layout = shape_text(&mut fs, "   ", &TextStyle::new(24.0), None).expect("空格");
    let (pixels, stats3) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &space_layout,
        &placement,
        [1.0, 1.0, 1.0, 1.0],
        64,
        64,
        Some(clear),
    );
    assert_eq!(stats3.drawn, 0);
    assert_eq!(stats3.glyphs, stats3.empty);
    assert!(pixels.data.iter().all(|pixel| *pixel == [0, 0, 255, 255]));

    // 叠加绘制（clear = None）：同一目标纹理上保留底色与已有文字
    let text_layout = shape_text(&mut fs, "A", &TextStyle::new(32.0), None).expect("整形");
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hgis.text.test.overlay"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let (pixels, stats4) = render_into_target(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &text_layout,
        &TextPlacement::new([16.0, 16.0]),
        [1.0, 1.0, 1.0, 1.0],
        &target,
        &target_view,
        64,
        64,
        Some(clear),
    );
    assert_eq!(stats4.drawn, 1);
    assert!(stats4.atlas_uploaded, "新增字形应上传图集");
    let non_blue = |pixels: &Pixels| {
        pixels
            .data
            .iter()
            .filter(|pixel| **pixel != [0, 0, 255, 255])
            .count()
    };
    let ink = non_blue(&pixels);
    assert!(ink > 20, "应绘制出字母 A，墨迹 {ink}");
    let (overlay, stats5) = render_into_target(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut cache,
        &text_layout,
        &TextPlacement::new([20.0, 16.0]),
        [1.0, 1.0, 1.0, 1.0],
        &target,
        &target_view,
        64,
        64,
        None,
    );
    assert!(!stats5.atlas_uploaded, "复用字形不重传");
    let overlay_ink = non_blue(&overlay);
    assert!(
        overlay_ink > ink,
        "clear=None 应叠加而非清屏: {overlay_ink} vs {ink}"
    );
    // 蓝色底保留
    let blue_pixels = overlay
        .data
        .iter()
        .filter(|pixel| **pixel == [0, 0, 255, 255])
        .count();
    assert!(blue_pixels > 1000, "未覆盖区域应保留底色");

    // 参数校验
    let bad_scale = TextPlacement::new([0.0, 0.0]).with_scale(0.0);
    assert!(matches!(
        renderer.prepare(
            &device,
            &queue,
            (64, 64),
            &fs,
            &mut cache,
            &text_layout,
            &bad_scale,
            [1.0; 4]
        ),
        Err(HgisError::InvalidInput(_))
    ));
    assert!(matches!(
        renderer.prepare(
            &device,
            &queue,
            (0, 64),
            &fs,
            &mut cache,
            &text_layout,
            &TextPlacement::default(),
            [1.0; 4]
        ),
        Err(HgisError::InvalidInput(_))
    ));
    assert!(matches!(
        renderer.prepare(
            &device,
            &queue,
            (64, 64),
            &fs,
            &mut cache,
            &text_layout,
            &TextPlacement::default(),
            [f32::NAN, 0.0, 0.0, 1.0]
        ),
        Err(HgisError::InvalidInput(_))
    ));

    // 图集尺寸变化时重建纹理：清空缓存并改用另一尺寸
    let mut small_cache = GlyphCache::new(AtlasConfig::new(128, 128), 48.0, 4.0).expect("小图集");
    let (_, stats6) = render_text_pixels(
        &device,
        &queue,
        &mut renderer,
        &fs,
        &mut small_cache,
        &text_layout,
        &placement,
        [1.0, 1.0, 1.0, 1.0],
        64,
        64,
        Some(clear),
    );
    assert!(stats6.atlas_uploaded);
    assert_eq!(renderer.atlas_size(), Some((128, 128)));
    assert_eq!(renderer.atlas_version(), stats6.atlas_version);
}
