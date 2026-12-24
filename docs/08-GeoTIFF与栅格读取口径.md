# 08 · GeoTIFF 与栅格读取口径（T0025）

实现：`crates/hgis-data/src/raster/`（`mod.rs` 公共数据类型、`geotiff.rs` GeoTIFF 解析/按需瓦片读取/缓存/视口视图、`overview.rs` 概览生成与 `.hgisovr` 缓存、`range.rs` 字节范围数据源、`tests.rs` 9 项测试）。

> 依赖说明：使用已缓存的 `tiff 0.11.3` 解码经典 TIFF / BigTIFF（条带或瓦片、Deflate/LZW/JPEG 等压缩与预测器由该 crate 支持）；离线缓存无 GDAL，因此地理标签解析、概览金字塔与缓存均自研。

## 1. 数据模型

- `RasterDataType`：`UInt8 / Int8 / UInt16 / Int16 / UInt32 / Int32 / Float32 / Float64`（`bytes_per_sample`、`is_float`、`label`）。
- `RasterData`：类型化样本缓冲，**行优先、波段交错**，`index = (row * width + col) * bands + band`；提供 `zeros`、`get_f64`、`set_f64`（整数四舍五入并截断，NaN 写 0）、`to_le_bytes` / `from_le_bytes`、`from_f64_values`、`to_f64_vec`。
- `RasterWindow { x, y, width, height }`：像素窗口（左上原点，`[x, x+width) × [y, y+height)`）。
- `RasterTile { width, height, bands, data_type, data, nodata }`：读取结果；`value` 取原始值，`is_nodata` 判定 NoData（`nodata` 为 NaN 时按 `is_nan`），`masked_value` 对 NoData 返回 `None`。
- `ChunkLayout { kind: Strip|Tile, chunk_width, chunk_height, chunks_across, chunks_down }`：条带时 `chunks_across = 1`、`chunk_width = 图像宽`、`chunk_height = RowsPerStrip`；瓦片时 `chunk_width/height = TileWidth/TileLength`，块数按向上取整。
- `RasterLevelInfo`：层级元数据（宽高、波段、类型、`GeoTransform`、`scale`、`nodata`、`chunk_layout`、`embedded`、`from_cache`）；`is_overview()` 为 `scale < 1 - 1e-12`，`extent()` 由变换计算。

## 2. 地理变换（`GeoTransform`）

与 GDAL 六参数一致：

```
x = origin_x + col * pixel_width + row * x_skew
y = origin_y + col * y_skew     + row * pixel_height
```

- 字段：`origin_x (gt0), origin_y (gt3), pixel_width (gt1), pixel_height (gt5), x_skew (gt2), y_skew (gt4)`；
- `north_up(ox, oy, pw, ph)` 接收正的像素地面尺寸，内部存 `pixel_height = -|ph|`；`from_gdal` / `to_gdal` 互转；
- `pixel_to_world` / `world_to_pixel`（2×2 行列式非有限或为 0 时返回 `None`）；`resolution()` 返回绝对分辨率；`is_north_up()` 判断无旋转北朝上；
- `extent(width, height)`：四角转换后外包矩形，尺寸为 0 或非有限返回 `None`；
- 无地理标签时默认像素坐标系 `[0, 0, 0, 0, 0, -1]`。

### GeoTIFF 标签解析优先级

1. `ModelTransformationTag (34264)`：16 个 double 的 4×4 行主序矩阵（非全 0 时优先），`gt = [m3, m0, m1, m7, m4, m5]`；
2. `ModelPixelScaleTag (33550)` + `ModelTiepointTag (33922)`：`sx, sy > 0` 且有限时 `origin_x = x - i*sx`、`origin_y = y + j*sy`、`pixel_width = sx`、`pixel_height = -sy`、斜切为 0；
3. 否则使用默认像素变换。

`GeoKeyDirectoryTag (34735)` 解析（仅 `location == 0` 的内联值）：

- `GTRasterTypeGeoKey (1025)`：`2 = PixelIsPoint` 时按面积约定平移原点 `origin_x -= 0.5*pixel_width`、`origin_y -= 0.5*pixel_height`；
- `ProjectedCSTypeGeoKey (3072)` 优先于 `GeographicTypeGeoKey (2048)`；值非 0 且非 32767（用户自定义）时得到 `epsg` 与 `crs = "EPSG:{code}"`，否则均为 `None`。

`GDAL_NODATA (42113)`：ASCII 去空白/NUL 后解析，`nan`（不区分大小写）→ `NaN`，其余有限数；无法解析视为无 NoData。`NewSubfileType (254)`：bit0（降采样）或尺寸小于基础层的后续 IFD 作为内嵌概览，bit2（透明掩膜）跳过。

## 3. 打开与层级收集（`GeoTiff`）

- `open(path)` / `open_with_cache(path, cache_bytes)` / `open_source(Arc<dyn ByteRangeSource>)`；
- 基础层固定为第 0 个 IFD；顺序遍历后续 IFD（`next_image`），解析失败的 IFD 跳过；概览层使用**自身**的尺寸/波段/类型/分块/NoData（无 NoData 时继承基础层），地理变换由基础层按 `sx = 基础宽 / 概览宽`、`sy = 基础高 / 概览高` 派生：
  `pixel_width *= sx`、`pixel_height *= sy`、`x_skew *= sy`、`y_skew *= sx`、原点不变；`scale = 概览宽 / 基础宽`；
- 层级顺序：基础层在下标 0，概览层按 `scale` 从高到低排序（内嵌概览与缓存/内存概览不会同时追加：`ensure_overviews` 在已有任何概览层时直接复用）；
- 访问器：`levels()`、`level(i)`、`base()`、`crs()`、`epsg()`、`nodata()`、`bands()`、`data_type()`、`width()`、`height()`、`extent()`、`has_overviews()`、`tile_size()`、`chunk_layout()`、`path()`、`overview_cache_path()`。

### 样本类型映射

| 位深 | SampleFormat | 结果 |
| --- | --- | --- |
| 8 | 1 无符号 / 2 有符号 | `UInt8` / `Int8` |
| 16 | 1 / 2 | `UInt16` / `Int16` |
| 32 | 1 / 2 / 3 | `UInt32` / `Int32` / `Float32` |
| 64 | 3 | `Float64` |

其他组合（1/2/4/12 位、16 位浮点、32/64 位整数等）返回 `DataError::UnsupportedRaster`。TIFF 解码异常映射：I/O 的 `Unsupported` → `UnsupportedRaster`，tiff `UnsupportedError` → `UnsupportedRaster`，其余 → `InvalidRaster`。

## 4. 按需瓦片读取与瓦片缓存

- `read_window(window)` 读取基础层；`read_level_window(level, window)` 读取指定层；窗口自动裁剪到该层范围，完全越界返回 0×0 空瓦片；层级下标越界返回 `InvalidRaster`；
- 只解码与窗口相交的块（`cx ∈ [x0/cw, (x1-1)/cw]`，`cy` 同理）；每块经 `tiff::Decoder::read_chunk` 解码后按 `(level, plane, chunk_x, chunk_y)` 缓存；
- **平面存储**（`PlanarConfiguration = 2`）：每个块只含一个波段平面，解码下标 = `plane * chunks_per_plane + in_plane_index`，读取窗口时按波段逐个平面取块并交错写回输出；
- 分块拼装使用同类型切片拷贝（`copy_samples`），越界边缘块按 `chunk_data_dimensions` 只拷贝有效区域；
- **LRU 瓦片缓存**（`TileCache`）：容量默认 `DEFAULT_TILE_CACHE_BYTES = 64 MiB`；命中刷新时间戳，超出容量按最久未使用淘汰；单块字节数大于容量时不缓存（仍正常返回数据）；`cache_stats()` 返回 `TileCacheStats { hits, misses, evictions, cached_chunks, cached_bytes, capacity_bytes }`；`set_cache_capacity(bytes)` 立即淘汰超额块，`clear_cache()` 清空条目但保留命中/未命中计数；
- 内存概览层（未启用磁盘缓存时生成）以原始交错字节保存在 `LevelStorage::Memory`，同样按行块读取并经过瓦片缓存。

## 5. 视口视图（`RasterView`）

`GeoTiff::view(extent, width, height)`（或 `RasterView::new`）：

1. 校验 `width/height > 0`、`extent` 宽高均 `> 0`；
2. 计算所需分辨率比例：

```
need = max(base_px_x * width / extent.width(), base_px_y * height / extent.height())
```

3. 在所有 `level.scale + 1e-9 >= need` 的层级中选择 `scale` 最小者（分辨率最粗但足够覆盖输出）；若无满足者（放大超过基础层分辨率）选择基础层；
4. 将 `extent` 四角经所选层 `world_to_pixel` 反算，取 `floor(min)` 与 `ceil(max)` 并裁剪到该层范围，得到读取窗口；
5. `read()` 返回所选层原生分辨率的瓦片（不做重采样，重采样留给渲染层）；
6. `level()`、`level_info()`、`window()`、`requested_extent()`、`requested_size()`、`is_overview_hit()`（`level > 0`）。

## 6. 概览生成与缓存（`ensure_overviews`）

### 6.1 选项与结果

- `OverviewOptions`：默认 `Resampling::Average`、`factor = 2`、`min_size = 256`、`max_levels = 8`、启用缓存（默认路径 `<源文件>.hgisovr`）；链式构造 `with_resampling / with_factor / with_min_size / with_max_levels / with_cache / with_cache_path`，访问器 `resampling / factor / min_size / max_levels / cache_enabled / cache_path / cache_bytes`；
- `Resampling`：`Nearest`（取源窗口左上角像素）、`Average`（源窗口内非 NoData 且有限样本求平均；全 NoData 时写 NoData，无 NoData 且无有效值时写 NaN）；整数类型按四舍五入落盘；
- 流程：
  1. `factor < 2` → `InvalidRaster`；
  2. 已存在概览层（内嵌/缓存/内存）→ 直接返回 `OverviewInfo { generated: 0, from_cache: 任一概览层来自缓存 }`；
  3. 启用缓存且源为本地文件：先计算指纹并尝试读取 `.hgisovr`，指纹匹配则挂载缓存层并返回 `from_cache = true, generated = 0`；
  4. 否则读取基础层全图，循环 `while max(cur_w, cur_h) > min_size && generated < max_levels`：`next = ceil(cur / factor)`（至少 1），逐层下采样，直到尺寸不再变化；
  5. 启用缓存时写入 `.hgisovr`（临时文件 + 原子重命名）并挂载为 `LevelStorage::Raw`（`embedded = false, from_cache = true`）；未启用缓存或无本地路径时挂载为 `LevelStorage::Memory`（`from_cache = false`）；
- `OverviewInfo { cache_path, from_cache, generated, total_levels, levels: Vec<OverviewLevelSummary { width, height, scale, from_cache }> }`；
- 概览层变换与内嵌概览同规则（原点不变、像素按宽高比例放大、`scale = 概览宽 / 基础宽`），范围与基础层一致；概览数据按行块（每块 256 行）读取，经同一瓦片缓存。

### 6.2 `.hgisovr` 缓存格式（小端）

```
"HGISOVR1"（8 字节魔数）| u16 版本(=1) | u16 标志(0)
u64 源文件字节数 | u64 源修改时间(Unix 纳秒) | u64 头部样本 FNV-1a 哈希
u32 基础宽 | u32 基础高 | u16 波段数 | u8 数据类型编码 | u8 保留
u32 概览层数
每层 44 字节：u32 宽 | u32 高 | u16 波段数 | u8 类型编码 | u8 是否有 NoData
              f64 scale | f64 NoData(无则 0) | u64 数据偏移 | u64 数据字节数
各层原始交错样本数据（小端）
```

- 指纹 = 文件长度 + 修改时间（纳秒）+ 前 4096 字节 FNV-1a 哈希 + 基础层宽高/波段/类型；任一不匹配、魔数/版本不符、层数越界、尺寸或数据长度校验失败、偏移越界均视为缓存无效（重新生成并覆盖，不报错）；
- 数据类型编码：1..8 对应 `UInt8, Int8, UInt16, Int16, UInt32, Int32, Float32, Float64`。

## 7. 字节范围数据源与 COG 占位

- `ByteRangeSource` trait：`size() -> Option<u64>`、`read_range(offset, len) -> Result<Vec<u8>>`、`label()`；
- `FileRangeSource::open(path)`：互斥文件句柄定位读取，越过末尾返回较短切片，`len()/is_empty()`；
- `HttpRangeSource::new(url)`：**COG HTTP Range 占位**，保留 `url()` 与接口，`size()` 返回 `None`，`read_range` 返回 `UnsupportedRaster("COG Range 远程读取尚未接入: {url}")`；
- `RangeReader`：将 `ByteRangeSource` 适配为 `Read + Seek`，供 `tiff::Decoder` 按需读取；`SeekFrom::End` 在数据源长度未知时返回 `Unsupported`；
- `GeoTiff::open_source(Arc::new(HttpRangeSource::new(url)))` 经统一解码路径打开，错误映射为 `DataError::UnsupportedRaster`（含 URL）。

## 8. API 示例

```rust
use hgis_data::{GeoTiff, OverviewOptions, RasterWindow, Resampling};
use hgis_geom::Extent;

let mut raster = GeoTiff::open("dem.tif")?;
println!("{}x{} {} {:?}", raster.width(), raster.height(), raster.data_type().label(), raster.crs());

// 按窗口只读所需瓦片
let tile = raster.read_window(RasterWindow::new(0, 0, 512, 512))?;
let value = tile.masked_value(0, 10, 10);

// 生成/复用概览并写入 dem.tif.hgisovr
let info = raster.ensure_overviews(&OverviewOptions::new().with_resampling(Resampling::Average))?;
println!("新生成 {} 层，共 {} 层", info.generated, info.total_levels);

// 视口视图：自动命中概览层
let view = raster.view(raster.extent().unwrap(), 800, 600)?;
let tile = view.read()?;
```

## 9. 错误与限制

- 错误变体：`InvalidRaster`（文件损坏、尺寸/分块异常、层级越界、缓存数据不完整、选项非法）、`UnsupportedRaster`（样本类型不支持、COG 远程占位）、`Io`（缓存文件写入失败）；
- 当前不支持：1/2/4/12 位与 64 位整数/16 位浮点样本；COG 远程 Range 网络读取（仅占位）；重投影/重采样到目标分辨率（由渲染层负责）；BigTIFF 与压缩由 `tiff` crate 解码，未额外实现；
- 内嵌概览依赖后续 IFD 与基础层尺寸关系识别，非标准子 IFD（SubIFD）概览暂不解析。

## 10. 测试（`cargo test -p hgis-data raster`，9 项）

1. `geotransform_math_and_extent`：仿射正反算、斜切、范围、退化与默认变换；
2. `geotiff_tags_crs_nodata_and_multiband`：多波段条带、GeoKey CRS、NoData 掩膜、部分/裁剪/越界窗口、层级越界；
3. `geotiff_model_transformation_and_pixel_is_point`：ModelTransformation 旋转矩阵、PixelIsPoint 半像素平移、无地理标签默认变换；
4. `geotiff_tiled_reads_only_intersecting_chunks_and_caches`：瓦片只读相交块、缓存命中/未命中统计、跨 4 瓦片窗口、LRU 淘汰、容量与清空、小容量不缓存超限块；
5. `geotiff_planar_multiband_and_float_nodata`：平面存储多波段、NaN NoData、跨条带窗口；
6. `geotiff_embedded_overviews_and_view_selection`：内嵌概览识别与变换、视口选层（4×4/8×8/16×16/放大/局部/不相交）、参数校验；
7. `overviews_generated_average_cache_and_reuse`：均值概览逐层数值、NoData 跳过、`.hgisovr` 写入与命中、重新打开加载缓存、源文件替换后指纹失效重建；
8. `overviews_nearest_memory_and_options`：最近邻与内存概览、自定义缓存路径、最大层数、因子校验、默认选项；
9. `geotiff_range_sources_and_errors`：`FileRangeSource`/`RangeReader`、自定义源打开、`HttpRangeSource` COG 占位错误、非法/缺失文件、不支持样本类型。
