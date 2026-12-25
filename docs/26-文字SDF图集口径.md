# 26 · 文字 SDF 图集口径（T0036）

> 任务：T0036「文字 SDF 图集」（P0 / E03，L，依赖 T0030）。
> 交付：cosmic-text shaping、swash 光栅化、SDF 生成、字形图集、缓存、中英文混排。
> 验收：中英文标注清晰；旋转/缩放无锯齿；图集不爆。
> 验证：`cargo test -p hgis-render text`（9 项：6 项 CPU + 3 项 GPU 离屏渲染）。

## 1. 模块与公开 API

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-render/src/text/sdf.rs` | `SdfBitmap`（带外扩的 8-bit SDF 位图）、`from_alpha`（覆盖率掩膜 → SDF）、`decode`/`distance_at`/`sample`（解码与双线性采样）、`encode_distance`、`aa_coverage`、`smoothstep`、`validate_spread` |
| `crates/hgis-render/src/text/raster.rs` | `GlyphRasterizer`（swash 光栅化：`FontRef` + `ScaleContext`，固定基础字号与 `spread`）、`RasterizedGlyph`（SDF + `left`/`top` 放置 + `is_empty`） |
| `crates/hgis-render/src/text/atlas.rs` | `GlyphKey`（`font_id + glyph_id`）、`AtlasConfig`（默认 1024×1024、padding 1）、`GlyphAtlas`（Shelf 打包、增量/重排、固定帧内字形、LRU 淘汰、`version`、`AtlasStats`）、`GlyphSlot` |
| `crates/hgis-render/src/text/cache.rs` | `GlyphCache`（光栅化 + 图集 + 空字形表）、`GlyphEntry`（UV/尺寸/放置/spread/是否空字形）、`CacheStats`、帧固定 `begin_frame`/`end_frame` |
| `crates/hgis-render/src/text/shaper.rs` | `TextStyle`（字号/行高/字体族/字重/斜体/对齐/换行）、`TextAlign`、`TextWrap`、`TextShaper`/`shape_text`（cosmic-text 高级整形 + 系统字体回退）、`TextLayout`/`TextLine`/`ShapedGlyph` |
| `crates/hgis-render/src/text/renderer.rs` | `GlyphInstance`（4 角点 + UV + 颜色，64 字节）、`TextPlacement`（原点/旋转/缩放）、`build_glyph_instances`、`TextRenderer`（管线、图集纹理同步、实例缓冲、`prepare`/`draw`/`render`）、`TextStats` |
| `crates/hgis-render/src/text/text.wgsl` | 文字着色器：实例化三角带四边形；片元采样 R8 SDF，`fwidth` + 解析下界抗锯齿，alpha 混合 |
| `crates/hgis-render/src/text/tests.rs` | 9 项测试（6 CPU + 3 GPU，见 §7） |
| `crates/hgis-render/src/text/mod.rs` | 模块文档与重导出；常量 `DEFAULT_SDF_BASE_SIZE = 48`、`DEFAULT_SPREAD = 4`、`DEFAULT_ATLAS_SIZE = 1024` |

依赖：`cosmic-text = 0.17`（`default-features = false`，启用 `std` + `swash`，MSRV 1.80 兼容 workspace 的 1.85）、
`swash = 0.2`（实际解析 0.2.11）、`fontdb = 0.23`（`std` + `fs` + `memmap`）。

### 1.1 用法

```rust
// 1) 整形（中英文混排、自动回退系统字体）
let mut shaper = TextShaper::new();
let layout = shaper.shape("HGIS 地图 123", &TextStyle::new(32.0).with_align(TextAlign::Center), Some(400.0))?;

// 2) 每帧准备并绘制（可在同一渲染通道内多次 prepare+draw 叠加多段文字）
let mut cache = GlyphCache::with_defaults()?;
let mut text = TextRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
let placement = TextPlacement::new([120.0, 80.0]).with_rotation(0.35).with_scale(1.2);
let stats = text.render(
    &device, &queue, &mut encoder, &target_view, (width, height), Some(wgpu::Color::TRANSPARENT),
    shaper.font_system(), &mut cache, &layout, &placement, [1.0, 1.0, 1.0, 1.0],
)?;
```

| API | 说明 |
| --- | --- |
| `shape_text(&mut FontSystem, text, &TextStyle, max_width: Option<f32>) -> Result<TextLayout>` | 整形并排版；`max_width` 为 `None` 不换行（单行），`Some(w)` 按 `TextWrap` 自动换行并对齐 |
| `TextLayout::{glyphs, lines, width, height, font_size, is_empty, glyph_at_cluster}` | 字形列表（屏幕布局坐标：`x` 从左、`y` 为基线向下）、行信息（`width/top/baseline/height/glyph_range`）、整体包围尺寸 |
| `GlyphCache::ensure(&FontSystem, GlyphKey) -> Result<GlyphEntry>` | 命中图集/空字形表直接返回；未命中则 swash 光栅化 + SDF + 入图集；空字形（空格等）只记入空字形表 |
| `GlyphCache::begin_frame` / `end_frame` | 标记一帧（可嵌套）；帧内已用字形被固定，不会被同帧后续插入淘汰 |
| `build_glyph_instances(&FontSystem, &mut GlyphCache, &TextLayout, &TextPlacement, color)` | 纯 CPU：确保全部字形缓存并生成屏幕空间四边形实例（可独立测试/批处理） |
| `TextRenderer::prepare(...) -> Result<TextStats>` / `draw(&RenderPass)` | 分步接口：写视口/图集参数、实例缓冲、同步图集；在自定义渲染通道中 `draw` |
| `TextRenderer::render(...)` | 便捷接口：`prepare` + 新建渲染通道（`clear: Some` 清屏、`None` 叠加） |
| `TextRenderer::{sync_atlas, atlas_version, atlas_size, format}` | 手动同步图集（返回是否上传）、当前图集版本/尺寸、目标格式 |

## 2. SDF 生成与编码

- **输入**：swash 以基础字号（默认 `base_size = 48px`）光栅化的 8-bit alpha 覆盖率掩膜（`Format::Alpha`、`hint(false)`）。
- **外扩**：`pad = ceil(spread)`（默认 `spread = 4px`），输出尺寸 `(w + 2·pad) × (h + 2·pad)`；外扩区域视为外部。
- **二值化**：`inside = alpha >= 128`；分别对 `outside`（求内部像素到外部距离）与 `inside`（求外部像素到内部距离）
  做 Felzenszwalb–Huttenlocher 精确欧氏距离变换（先列后行两趟，O(N)）。
- **有符号距离**（单位：基础字号像素，内部为正）：
  - 内部像素：`d = sqrt(dist_to_outside) - 0.5`；
  - 外部像素：`d = -(sqrt(dist_to_inside) - 0.5)`；
  - 掩膜内部分覆盖像素（`0 < alpha < 255`）：改用 `d = alpha / 255 - 0.5` 做亚像素修正。
- **编码**：`value = round(255 × clamp(d / spread × 0.5 + 0.5, 0, 1))`；`128` 即轮廓边缘（`decode(128) ≈ 0`），
  0 = 远外部（`-spread`），255 = 远内部（`+spread`）。`spread` 必须有限且位于 `(0, 32]`（`MAX_SPREAD = 32`）。
- **采样** `SdfBitmap::sample(u, v)`：归一化 UV、像素中心 `(x+0.5)/width`、越界钳制到边缘；空位图返回 0（远外部）。
- **CPU 抗锯齿参考** `aa_coverage(sdf_value, spread, screen_scale)`：`w = 0.5 / (spread × screen_scale)`，
  `smoothstep(0.5 - w, 0.5 + w, sdf_value)`；过渡带按屏幕像素计固定宽度，缩小字号时相对更宽、放大时更锐利。
- 注意：8-bit 量化下最外圈 padding 环不一定恰好为 0（距字形 4px 处 `d ≈ -3.5`，编码约 16），仍在 `[-spread, 0]` 有效范围内。

## 3. 光栅化与字形缓存

- `GlyphRasterizer::new(base_size, spread)`：`base_size ∈ [4, 256]`（默认 48）、`spread ∈ (0, 32]`（默认 4）。
- `rasterize(&FontSystem, font_id, glyph_id)`：经 `fontdb::Database::with_face_data` 取字体字节 → `swash::FontRef::from_index`
  → `ScaleContext::builder(font).size(base_size).hint(false).build()` → `Render::new(&[Source::Outline])` + `Format::Alpha`；
  无轮廓/零尺寸字形返回 `RasterizedGlyph::empty(spread)`；字体不存在/数据无效返回 `HgisError::InvalidInput`；
  掩膜长度不符返回 `HgisError::Internal`。
- 放置信息：`left = placement.left - pad`、`top = placement.top + pad`（SDF 位图含外扩后的左上角相对笔尖的偏移；
  `top` 向上为正，绘制时 `y0 = glyph.y - top × scale`）。
- `GlyphCache`：键 `GlyphKey{font_id, glyph_id}`；`ensure` 查找顺序：图集命中（`hits`）→ 空字形表命中（`hits`）→
  未命中（`misses`）则光栅化（`rasterized`）→ 空字形插入空字形表并返回 `GlyphEntry::empty`（`uv = [0;4]`，不入图集）
  → 非空则 `atlas.insert` 并返回条目。
- `CacheStats`：`hits/misses/rasterized/empty_glyphs/evictions/repacks`（后两者合并自图集统计）；
  `get(&key)` 只读查询不触发光栅化（命中 `hits`、未命中 `misses`）；`clear()` 清空图集、空字形表与统计。
- 测试/多段文字共享 `FontSystem`：`FontSystem::new()` 加载系统字体较慢，建议进程内复用一个实例；无系统字体时测试跳过。

## 4. 图集打包与「图集不爆」

- **单页固定尺寸** `GlyphAtlas`：默认 `1024×1024` 单通道 R8（1 MiB），`AtlasConfig::new(w, h)` 合法范围 `16..=8192`，
  `padding`（默认 1）合法 `<= 16` 且 `2·padding < min(w, h)`；每字形槽位 `slot = (x, y, width, height)`，
  相邻槽位间保留 `padding` 像素间隔，UV 为 `[x/W, y/H, (x+w)/W, (y+h)/H]`。
- **Shelf 打包**：按高度降序、宽度降序、键升序排序后逐行放置（每行高度由首个字形决定，行内从左到右）；
  增量分配 `allocate_incremental` 优先在现有行中找高度足够且剩余宽度够的行，否则新开一行。
- **增量插入流程** `insert(key, sdf, left, top)`：
  1. 校验空位图/尺寸超容量 → `InvalidInput`；同键先移除旧槽；
  2. 尝试增量分配：成功则写入像素、创建槽位（`last_used = 当前 tick`）、`version += 1`；
  3. 失败则全量重排 `pack_shelves`（压缩空洞，旧字形像素按新位置拷贝），仍放不下则循环：
     淘汰「本帧未使用」（`last_used < pin_tick`）中 `last_used` 最小者（LRU）→ 重排，直到容纳新字形；
     若图集被本帧字形占满、无可淘汰者 → 返回 `HgisError::InvalidInput`（**不淘汰本帧字形**）。
- **帧固定**：`begin_frame()` 递增 `tick` 并设置 `pin_tick = Some(tick)`；`end_frame()` 清除固定。
  `GlyphCache::begin_frame`/`end_frame` 支持嵌套深度（最外层驱动图集）；`build_glyph_instances` 内部自动配对调用。
- **版本与统计**：`version` 在布局/像素/清空变化时递增，`TextRenderer::sync_atlas` 仅当版本变化（或首次/尺寸变化）时整张上传；
  `AtlasStats{hits, misses, insertions, evictions, repacks, glyphs}`；`used_ratio()` 统计已占像素比例。
- **不爆保证**：图集尺寸固定（不随字形数增长），任意数量唯一字形下内存上限为 `W×H` 字节 + 槽位表；
  单字形（含外扩）大于图集可用区域时直接报 `InvalidInput`。

## 5. 整形与中英文混排

- **引擎**：cosmic-text `FontSystem` + `Buffer`，`Shaping::Advanced`（Harfrust shaping、bidi、脚本分割与系统字体回退）；
  macOS 使用 `PlatformFallback`（Han → PingFang SC 等，拉丁/符号走 `.SF NS`/`Menlo` 等）。
- **样式** `TextStyle`：`font_size`（有限、`(0, 2048]`，默认 16）、`line_height`（默认 `1.25 × font_size`）、
  `family: Option<String>`（非空白；`None` 走系统默认与回退）、`weight`（`1..=1000`，默认 400）、`italic`（默认 false）、
  `align`（`Left/Center/Right`，默认 Left）、`wrap`（`None/Word/Glyph/WordOrGlyph`，默认 `WordOrGlyph`）。
- **布局坐标**：`glyph.x = cosmic glyph.x + font_size × x_offset`，`glyph.y = run.line_y + glyph.y - font_size × y_offset`
  （`y` 为基线向下；`line_y` 为行基线）。`TextLine{line_index, width, top, baseline, height, glyph_range}`；
  `TextLayout.width = max(line.width)`、`height = max(line.top + line.height)`；`ShapedGlyph` 记录
  `font_id/glyph_id/x/y/font_size/line/cluster/level`（cluster 为原文字节范围，`level` 为 bidi 层级）。
- **对齐**：`Align::Left/Center/Right` 由 cosmic-text 在 `Buffer::set_text` 中按 `max_width` 对齐；
  **换行**：`max_width = None` 不限制（单行），`Some(w)` 需有限且 `> 0`，按 `TextWrap` 断行（CJK 逐字、拉丁按词）。
- 参数校验：`TextStyle::validate` 与 `shape_text` 对非法字号/行高/字重/字体族/`max_width` 返回 `HgisError::InvalidInput`。

## 6. GPU 渲染与抗锯齿

- **实例** `GlyphInstance`（64 字节，`repr(C)`，`bytemuck`）：`corners: [[f32;2];4]`（屏幕像素 TL/TR/BL/BR）、
  `uv: [u0,v0,u1,v1]`、`color: [r,g,b,a]`；顶点属性：角点（`Float32x2`，location 0，step=Vertex）+ 实例（location 1..4 角点、
  5 UV、6 颜色，step=Instance）；4 顶点三角带 `draw(0..4, 0..instances)`。
- **变换** `build_glyph_instances`：
  - 布局→字形尺度 `glyph_scale = glyph.font_size / base_size`；
  - 四边形 `x0 = glyph.x + left × glyph_scale`、`y0 = glyph.y - top × glyph_scale`、`x1 = x0 + width × glyph_scale`、
    `y1 = y0 + height × glyph_scale`（布局坐标，未乘放置缩放）；
  - 放置变换 `screen = origin + pscale × R(rotation) × (lx, ly)`，
    `R(θ) = [[cosθ, -sinθ], [sinθ, cosθ]]`（屏幕 y 向下，正角度顺时针）；旋转/缩放不改 UV。
  - 颜色校验有限并钳制到 `0..=1`；空字形跳过并计入 `empty`；`placement` 非法（非有限/scale ≤ 0）返回 `InvalidInput`。
- **着色器** `text.wgsl`：
  - 顶点 `vs_text`：按 `corner` 在四角点间双线性插值屏幕位置（视口 uniform 转 NDC），UV 矩形按同一 `corner` 插值；
  - 片元 `fs_text`：`sdf = textureSample(atlas, sampler, uv).r`；
    `dx = dpdx(uv) × atlas_size`、`dy = dpdy(uv) × atlas_size`，`texels_per_px = max(|dx|, |dy|)`；
    解析下界 `analytic = texels_per_px / (2·spread) × 0.75`（SDF 归一化梯度上限 `1/(2·spread)` 每基础字号像素）；
    `w = max(fwidth(sdf) × 0.75, analytic, 1e-4)`；`coverage = smoothstep(0.5 - w, 0.5 + w, sdf)`；
    输出 `vec4(color.rgb, color.a × coverage)`，管线使用标准 `ALPHA_BLENDING`、`TriangleStrip`、`cull_mode: None`。
  - **为何需要解析下界**：`fwidth(sdf)` 按 2×2 像素块求导，在局部平坦的块上可能低估跨越块边界的真实梯度，
    导致相邻像素覆盖率 0↔1 硬跳变；用 UV 导数给出的解析梯度上限兜底后，旋转/缩放时过渡带稳定在 ~1–2 屏幕像素，
    与块划分无关。缩放/旋转下 SDF 分辨率无关，因此无位图放大锯齿。
- **uniform** `TextParams`（32 字节，binding 2，`VERTEX_FRAGMENT`）：`viewport = (w, h, 0, 0)`、
  `atlas = (atlas_w, atlas_h, spread, 0)`；每帧 `prepare` 写入（32 字节开销可忽略），图集尺寸/spread 随 `GlyphCache` 变化自动生效。
- **图集纹理**：`R8Unorm`，`TEXTURE_BINDING | COPY_DST`，尺寸取自 `GlyphCache`；尺寸变化重建纹理/视图/绑定组并置版本为
  `u64::MAX` 强制上传；上传时行距按 `COPY_BYTES_PER_ROW_ALIGNMENT`（256）对齐，未对齐（如 128 宽）先重排暂存。
- **采样器**：`Linear/Linear`、`Nearest` mip、`lod 0..0`、`ClampToEdge`（图集槽位含外扩 padding，边缘插值安全）。
- **实例缓冲**：初始 256 个字形，不足时按 `next_power_of_two` 扩容并重建缓冲；`TextStats` 返回
  `glyphs/drawn/empty/atlas_uploaded/atlas_version/atlas_glyphs`。

## 7. 测试

`cargo test -p hgis-render text`（9 项，全部通过；GPU 测试在无 Metal 适配器时跳过，无系统字体时相关测试跳过）：

CPU（6 项）：

| 测试 | 覆盖 |
| --- | --- |
| `sdf_encoding_and_distance_transform` | 5×5 方块 → 13×13 SDF：中心/外圈/轮廓内外 0.5px 编码值、对称单调、解码与双线性采样、亚像素修正（128/255/0）、空位图、参数校验、`aa_coverage` 单调性与缩放带宽 |
| `shaping_mixed_chinese_english` | 中英文混排单行整形、字形 x 单调、cluster 范围、CJK 字形步进约 1em 且位于拉丁之后、拉丁/中文光栅化 SDF 有墨迹、多行文本、自动换行行宽约束、左/中/右对齐 x 关系、样式与 `max_width` 校验 |
| `rasterization_swash_and_glyph_cache` | swash 光栅化 A（SDF 尺寸/外扩/外圈远外部）、缓存首次未命中→命中、图集版本仅插入时变化、中文字形槽位/UV 一致、空格不入图集且命中、只读 `get`、`clear`、光栅化器/缓存参数校验 |
| `atlas_packing_eviction_and_bounded_growth` | 128×128 小图集 60+ 唯一字形逐帧插入：触发淘汰与重排、占用率有界、槽位不越界/UV 一致/两两不重叠（含 padding）、最近字形像素有效；同帧固定字形占满报 `InvalidInput` 且保留本帧字形；单字形超容量报错；手动 LRU 访问保留 |
| `layout_instances_rotation_scale_and_uv` | 无旋转实例角点公式与 UV/颜色透传；旋转+缩放+平移角点匹配 `origin + scale·R·(base-origin)`；90° 旋转方向；空格跳过（实例+空字形=布局字形）；空布局；颜色钳制；非法颜色/缩放/旋转报错 |
| `sdf_rotated_scaled_edges_are_antialiased` | CPU 模拟 GPU 片元：字形「中」在旋转 {0, 0.5, π/2} × 缩放 {0.5, 1, 2} 下覆盖率有墨迹、最大值 > 0.8、存在足量中间覆盖率且相邻像素跳变 < 0.85 |

GPU 离屏渲染（3 项）：

| 测试 | 覆盖 |
| --- | --- |
| `gpu_render_mixed_text_clarity` | 36px「HGIS 地图 123」640×160 透明清屏：绘制字形数/空字形、首次上传图集与尺寸、墨迹与抗锯齿像素比例、白色文字 rgb≈alpha、两个中文字形区域与拉丁区墨迹、第二帧不重传且结果一致、红色「中」通道正确 |
| `gpu_rotated_scaled_text_antialiased` | 32px「地图 A」基准/旋转 0.6 rad/放大 2 倍：复用图集不重传、旋转与放大均保持墨迹与抗锯齿像素、相邻 alpha 跳变 ≤ 235（无锯齿）、放大包围盒约 2 倍、旋转包围盒与基准不同 |
| `gpu_text_atlas_sync_empty_and_errors` | 空文本仅清屏并首次上传；纯空格 0 实例；`clear=None` 在同一目标上叠加且保留底色；非法缩放/视口/颜色报错；改用 128×128 小图集时重建纹理并上传 |

## 8. 验收对应

| 验收项 | 对应实现与测试 |
| --- | --- |
| 中英文标注清晰 | cosmic-text 整形 + 系统字体回退（Han → PingFang SC）；48px 基础字号 SDF 光栅化；`gpu_render_mixed_text_clarity` 验证中英文字形均清晰成墨、抗锯齿像素充足、颜色正确 |
| 旋转/缩放无锯齿 | SDF 分辨率无关 + 片元 `fwidth` 与 UV 导数解析下界抗锯齿；`sdf_rotated_scaled_edges_are_antialiased`（CPU 模拟）与 `gpu_rotated_scaled_text_antialiased`（GPU 实测相邻跳变 ≤ 235、包围盒缩放） |
| 图集不爆 | 固定单页图集 + Shelf 打包 + 重排压缩 + 帧固定 LRU 淘汰 + 单字形超容量报错；`atlas_packing_eviction_and_bounded_growth` 验证 60+ 字形逐帧插入后占用率有界、槽位不重叠、本帧字形不被淘汰 |

## 9. 已知边界与后续

- **仅使用系统字体**：`FontSystem::new()` 加载本机字体；尚未支持从工程/资源目录注册自定义字体文件（TTF/OTF/TTC），
  也未提供字体回退顺序配置；跨平台字体差异由系统回退决定，验收以当前平台（macOS）为准。
- **不支持彩色字形/位图字形**：仅取 `Source::Outline` 的 alpha 轮廓（单色 SDF）；彩色 emoji（CBDT/sbix/COLR）与位图字体不渲染或退化为空字形。
- **无子像素定位**：字形坐标按整像素/浮点四边形定位但未做水平子像素相位补偿；极小字号（< 8px）下可能出现轻微粗细不均。
- **无富文本多字体混排**：一段文本一个 `TextStyle`；同一行内多字号/多颜色/加粗混排、文字描边/阴影/背景框属后续标注样式任务。
- **图集单页固定 1024²**：全部字形共享一张 R8 图集（1 MiB），无多页图集/动态扩容；超大批量不同字形时靠 LRU 淘汰，
  极端情况（同帧唯一字形总像素超过图集容量）返回 `InvalidInput`，需调用方拆分文本或增大 `AtlasConfig`。
- **图集整张上传**：图集 `version` 变化时整张上传（1 MiB），未做脏矩形增量上传；高频新增字形场景可优化为区域更新。
- **无标注冲突引擎**：标注避让/压盖/优先级/层级显隐属后续标注任务（T0037 之后）；当前仅提供单段文字的排版与绘制。
- **无文字度量缓存**：同一文本重复 `shape_text` 会重新整形；可结合调用方缓存 `TextLayout`（`TextLayout` 为纯数据可克隆）。
- **与渲染调度的集成**：尚未接入统一渲染调度/性能 HUD（T0037）；目前作为独立渲染器由调用方在目标渲染通道中 `prepare`/`draw`。
