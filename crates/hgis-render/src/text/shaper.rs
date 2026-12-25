//! 文字整形与排版（T0036）：基于 `cosmic-text`（harfrust shaping + fontdb 字体发现与回退）
//! 完成中英文混排、复杂脚本整形、自动换行与对齐，输出以屏幕像素（左上原点）为单位的字形布局。
//!
//! - 字体回退：`FontSystem` 默认加载系统字体，macOS 下按平台回退列表补齐中日韩字形
//!   （如 PingFang SC）；拉丁字符与中文可落在不同字体面（`font_id` 不同）；
//! - 每个字形记录笔尖/基线位置（已含 `x_offset`/`y_offset` 与行基线偏移）与所属行号，
//!   渲染时按 [`super::renderer::TextPlacement`] 统一缩放/旋转。

use cosmic_text::fontdb;
use cosmic_text::{
    Align as CosmicAlign, Attrs, Buffer, Family, FontSystem, Metrics, Shaping,
    Style as CosmicStyle, Weight, Wrap,
};

use hgis_core::{HgisError, Result};

/// 默认行高倍率（行高 = 字号 × 1.25）。
pub const DEFAULT_LINE_HEIGHT_SCALE: f32 = 1.25;
/// 允许的最大字号（像素）。
pub const MAX_FONT_SIZE: f32 = 2048.0;

/// 文本对齐方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// 左对齐。
    Left,
    /// 水平居中。
    Center,
    /// 右对齐。
    Right,
}

impl From<TextAlign> for CosmicAlign {
    fn from(value: TextAlign) -> Self {
        match value {
            TextAlign::Left => Self::Left,
            TextAlign::Center => Self::Center,
            TextAlign::Right => Self::Right,
        }
    }
}

/// 自动换行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextWrap {
    /// 不换行（仅按 `\n` 分行）。
    None,
    /// 按词换行。
    Word,
    /// 按字形换行（适合中文）。
    Glyph,
    /// 优先按词，单词放不下时按字形（中英文混排默认）。
    WordOrGlyph,
}

impl From<TextWrap> for Wrap {
    fn from(value: TextWrap) -> Self {
        match value {
            TextWrap::None => Self::None,
            TextWrap::Word => Self::Word,
            TextWrap::Glyph => Self::Glyph,
            TextWrap::WordOrGlyph => Self::WordOrGlyph,
        }
    }
}

/// 文本样式（字号、行高、字体家族、字重、斜体、对齐与换行）。
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    /// 字号（像素，> 0）。
    pub font_size: f32,
    /// 行高（像素，> 0）。
    pub line_height: f32,
    /// 字体家族名；`None` 使用默认无衬线并自动回退。
    pub family: Option<String>,
    /// 字重（1..=1000，常规 400、粗体 700）。
    pub weight: u16,
    /// 是否斜体。
    pub italic: bool,
    /// 对齐方式。
    pub align: TextAlign,
    /// 换行模式。
    pub wrap: TextWrap,
}

impl TextStyle {
    /// 指定字号的新样式（行高 = 字号 × 1.25，默认无衬线、常规字重、左对齐、中英文混排换行）。
    pub fn new(font_size: f32) -> Self {
        Self {
            font_size,
            line_height: font_size * DEFAULT_LINE_HEIGHT_SCALE,
            family: None,
            weight: 400,
            italic: false,
            align: TextAlign::Left,
            wrap: TextWrap::WordOrGlyph,
        }
    }

    /// 设置行高（像素）。
    pub fn with_line_height(mut self, line_height: f32) -> Self {
        self.line_height = line_height;
        self
    }

    /// 设置字体家族名。
    pub fn with_family(mut self, family: impl Into<String>) -> Self {
        self.family = Some(family.into());
        self
    }

    /// 设置字重（1..=1000）。
    pub fn with_weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }

    /// 设置斜体。
    pub fn with_italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }

    /// 设置对齐方式。
    pub fn with_align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    /// 设置换行模式。
    pub fn with_wrap(mut self, wrap: TextWrap) -> Self {
        self.wrap = wrap;
        self
    }

    /// 校验样式参数。
    pub fn validate(&self) -> Result<()> {
        if !self.font_size.is_finite() || self.font_size <= 0.0 || self.font_size > MAX_FONT_SIZE {
            return Err(HgisError::InvalidInput(format!(
                "字号无效: {}（需在 0..={MAX_FONT_SIZE} 像素内）",
                self.font_size
            )));
        }
        if !self.line_height.is_finite() || self.line_height <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "行高无效: {}",
                self.line_height
            )));
        }
        if self.weight == 0 || self.weight > 1000 {
            return Err(HgisError::InvalidInput(format!(
                "字重无效: {}（需在 1..=1000 内）",
                self.weight
            )));
        }
        if let Some(family) = &self.family {
            if family.trim().is_empty() {
                return Err(HgisError::InvalidInput("字体家族名不能为空".to_string()));
            }
        }
        Ok(())
    }
}

impl Default for TextStyle {
    fn default() -> Self {
        Self::new(16.0)
    }
}

/// 整形后的单个字形（坐标相对文本块左上角，单位像素，y 向下）。
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedGlyph {
    /// 字体面 ID（`fontdb`）。
    pub font_id: fontdb::ID,
    /// 字形下标。
    pub glyph_id: u16,
    /// 笔尖 x（行内位置，已含对齐偏移与 `x_offset`）。
    pub x: f32,
    /// 基线 y（已含行基线偏移与 `y_offset`）。
    pub y: f32,
    /// 该字形使用的字号（像素）。
    pub font_size: f32,
    /// 所属文本行下标（从 0 开始）。
    pub line: usize,
    /// 原文本簇字节范围（相对所属行文本，左闭右开）。
    pub cluster: (usize, usize),
    /// Unicode BiDi 嵌入级别（偶数 = 从左到右）。
    pub level: u8,
}

/// 排版后的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct TextLine {
    /// 原始文本行下标（按 `\n` 分行，从 0 开始）。
    pub line_index: usize,
    /// 行宽（像素）。
    pub width: f32,
    /// 行顶 y（相对文本块顶部，像素）。
    pub top: f32,
    /// 行基线 y（相对文本块顶部，像素）。
    pub baseline: f32,
    /// 行高（像素）。
    pub height: f32,
    /// 该行字形在 `TextLayout::glyphs` 中的范围（左闭右开）。
    pub glyph_range: (usize, usize),
}

/// 排版结果：字形列表、行信息与整体尺寸（像素）。
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    /// 按绘制顺序排列的字形（含空格等空字形）。
    pub glyphs: Vec<ShapedGlyph>,
    /// 行信息。
    pub lines: Vec<TextLine>,
    /// 文本块最大行宽（像素）。
    pub width: f32,
    /// 文本块总高度（像素）。
    pub height: f32,
    /// 排版字号（像素）。
    pub font_size: f32,
}

impl TextLayout {
    /// 是否没有可绘制字形（空文本或仅空行）。
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// 按字形 `cluster` 查找包含指定字节偏移的字形下标（相对该行文本）。
    pub fn glyph_at_cluster(&self, line: usize, offset: usize) -> Option<usize> {
        self.glyphs.iter().position(|glyph| {
            glyph.line == line && offset >= glyph.cluster.0 && offset < glyph.cluster.1
        })
    }
}

/// 文字整形器：持有 `FontSystem`（系统字体库 + 回退链）。
pub struct TextShaper {
    font_system: FontSystem,
}

impl std::fmt::Debug for TextShaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextShaper")
            .field("locale", &self.font_system.locale())
            .field("faces", &self.font_system.db().faces().count())
            .finish()
    }
}

impl Default for TextShaper {
    fn default() -> Self {
        Self::new()
    }
}

impl TextShaper {
    /// 新建整形器并加载系统字体（首次加载耗时，建议全局复用）。
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
        }
    }

    /// 使用已有 `FontSystem` 新建整形器。
    pub fn with_font_system(font_system: FontSystem) -> Self {
        Self { font_system }
    }

    /// 只读访问字体系统。
    pub fn font_system(&self) -> &FontSystem {
        &self.font_system
    }

    /// 可变访问字体系统（渲染时供字形缓存光栅化使用）。
    pub fn font_system_mut(&mut self) -> &mut FontSystem {
        &mut self.font_system
    }

    /// 整形并排版文本。
    ///
    /// - `max_width` 为 `Some(width)` 时按样式的换行模式自动换行；`None` 时仅按 `\n` 分行；
    /// - 返回的字形坐标相对文本块左上角（y 向下，基线为 `ShapedGlyph::y`），可直接交给
    ///   [`super::renderer::TextRenderer`] 按屏幕位置/旋转/缩放绘制。
    pub fn shape(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> Result<TextLayout> {
        shape_text(&mut self.font_system, text, style, max_width)
    }
}

/// 使用已有 `FontSystem` 整形并排版文本（[`TextShaper::shape`] 的自由函数版本，
/// 便于与字形缓存共享同一个字体系统）。
pub fn shape_text(
    font_system: &mut FontSystem,
    text: &str,
    style: &TextStyle,
    max_width: Option<f32>,
) -> Result<TextLayout> {
    style.validate()?;
    if let Some(width) = max_width {
        if !width.is_finite() || width <= 0.0 {
            return Err(HgisError::InvalidInput(format!(
                "最大宽度无效: {width}（需为正有限值）"
            )));
        }
    }
    let mut buffer = Buffer::new(
        font_system,
        Metrics::new(style.font_size, style.line_height),
    );
    if let Some(width) = max_width {
        buffer.set_size(font_system, Some(width), None);
    }
    buffer.set_wrap(font_system, style.wrap.into());
    let mut attrs = Attrs::new().weight(Weight(style.weight));
    if let Some(family) = &style.family {
        attrs = attrs.family(Family::Name(family));
    }
    if style.italic {
        attrs = attrs.style(CosmicStyle::Italic);
    }
    buffer.set_text(
        font_system,
        text,
        &attrs,
        Shaping::Advanced,
        Some(style.align.into()),
    );

    let mut glyphs = Vec::new();
    let mut lines = Vec::new();
    let mut width = 0.0f32;
    let mut height = 0.0f32;
    for run in buffer.layout_runs() {
        let start = glyphs.len();
        for glyph in run.glyphs {
            let x = glyph.x + glyph.font_size * glyph.x_offset;
            let y = run.line_y + glyph.y - glyph.font_size * glyph.y_offset;
            glyphs.push(ShapedGlyph {
                font_id: glyph.font_id,
                glyph_id: glyph.glyph_id,
                x,
                y,
                font_size: glyph.font_size,
                line: run.line_i,
                cluster: (glyph.start, glyph.end),
                level: glyph.level.number(),
            });
        }
        lines.push(TextLine {
            line_index: run.line_i,
            width: run.line_w,
            top: run.line_top,
            baseline: run.line_y,
            height: run.line_height,
            glyph_range: (start, glyphs.len()),
        });
        width = width.max(run.line_w);
        height = height.max(run.line_top + run.line_height);
    }
    Ok(TextLayout {
        glyphs,
        lines,
        width,
        height,
        font_size: style.font_size,
    })
}
