//! 字形光栅化（T0036）：从 `cosmic-text` 的 `FontSystem` 字体库取字体数据，
//! 用 `swash` 缩放并光栅化字形轮廓为 8-bit 覆盖率掩膜，再生成带外扩的 SDF 位图。
//!
//! 每个字形按固定基础字号（默认 48px）光栅化一次，渲染时通过 SDF 缩放/旋转，
//! 因此同一字形只需一份图集条目即可覆盖任意字号与旋转角度。

use cosmic_text::{FontSystem, fontdb};
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;

use hgis_core::{HgisError, Result};

use super::sdf::{SdfBitmap, validate_spread};

/// 默认 SDF 基础光栅字号（像素）。
pub const DEFAULT_BASE_SIZE: f32 = 48.0;
/// 允许的基础字号范围（像素）。
pub const MIN_BASE_SIZE: f32 = 4.0;
/// 允许的基础字号上限（像素）。
pub const MAX_BASE_SIZE: f32 = 256.0;

/// 光栅化后的单个字形：SDF 位图 + 相对笔尖/基线的放置信息。
#[derive(Debug, Clone, PartialEq)]
pub struct RasterizedGlyph {
    /// SDF 位图（含 `pad = ceil(spread)` 的外扩）。
    pub sdf: SdfBitmap,
    /// 位图左边缘相对笔尖（基线原点）的 x 偏移（基础字号像素，已含外扩）。
    pub left: i32,
    /// 位图上边缘相对基线的 y 偏移（基础字号像素，向上为正，已含外扩）。
    pub top: i32,
    /// 是否为空字形（空格、零宽字符等无墨迹字形）。
    pub is_empty: bool,
}

impl RasterizedGlyph {
    /// 空字形（不进入图集，仅保留步进）。
    pub fn empty(spread: f32) -> Self {
        Self {
            sdf: SdfBitmap::blank(spread),
            left: 0,
            top: 0,
            is_empty: true,
        }
    }
}

/// 字形光栅化器：持有 swash `ScaleContext`（内部复用缩放缓存与暂存缓冲）。
pub struct GlyphRasterizer {
    context: ScaleContext,
    base_size: f32,
    spread: f32,
}

impl std::fmt::Debug for GlyphRasterizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphRasterizer")
            .field("base_size", &self.base_size)
            .field("spread", &self.spread)
            .finish_non_exhaustive()
    }
}

impl GlyphRasterizer {
    /// 按基础字号与外扩新建光栅化器。
    pub fn new(base_size: f32, spread: f32) -> Result<Self> {
        if !base_size.is_finite() || !(MIN_BASE_SIZE..=MAX_BASE_SIZE).contains(&base_size) {
            return Err(HgisError::InvalidInput(format!(
                "SDF 基础字号无效: {base_size}（需在 {MIN_BASE_SIZE}..={MAX_BASE_SIZE} 像素内）"
            )));
        }
        validate_spread(spread)?;
        Ok(Self {
            context: ScaleContext::new(),
            base_size,
            spread,
        })
    }

    /// 基础光栅字号（像素）。
    pub fn base_size(&self) -> f32 {
        self.base_size
    }

    /// SDF 边缘外扩（像素）。
    pub fn spread(&self) -> f32 {
        self.spread
    }

    /// 光栅化指定字体的字形（`glyph_id` 来自 shaping）。
    ///
    /// 空字形（无轮廓/零尺寸）返回 [`RasterizedGlyph::empty`]；字体或字形数据无效返回错误。
    pub fn rasterize(
        &mut self,
        font_system: &FontSystem,
        font_id: fontdb::ID,
        glyph_id: u16,
    ) -> Result<RasterizedGlyph> {
        let base_size = self.base_size;
        let spread = self.spread;
        let context = &mut self.context;
        let rendered = font_system.db().with_face_data(
            font_id,
            |data, index| -> Result<Option<RasterizedGlyph>> {
                let font = swash::FontRef::from_index(data, index as usize)
                    .ok_or_else(|| HgisError::InvalidInput(format!("字体数据无效: {font_id:?}")))?;
                let mut scaler = context.builder(font).size(base_size).hint(false).build();
                let mut render = Render::new(&[Source::Outline]);
                render.format(Format::Alpha);
                let Some(image) = render.render(&mut scaler, glyph_id) else {
                    return Ok(None);
                };
                let width = image.placement.width;
                let height = image.placement.height;
                if width == 0 || height == 0 || image.data.is_empty() {
                    return Ok(None);
                }
                let expected = width as usize * height as usize;
                if image.data.len() != expected {
                    return Err(HgisError::Internal(format!(
                        "字形掩膜数据长度不匹配: 期望 {expected}，实际 {}",
                        image.data.len()
                    )));
                }
                let sdf = SdfBitmap::from_alpha(width, height, &image.data, spread)?;
                let pad = sdf.pad() as i32;
                Ok(Some(RasterizedGlyph {
                    sdf,
                    left: image.placement.left - pad,
                    top: image.placement.top + pad,
                    is_empty: false,
                }))
            },
        );
        let Some(rendered) = rendered else {
            return Err(HgisError::InvalidInput(format!(
                "字体不存在于字体库: {font_id:?}"
            )));
        };
        Ok(rendered?.unwrap_or_else(|| RasterizedGlyph::empty(spread)))
    }
}
