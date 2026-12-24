# 09 · GDAL 兼容层与 FileGDB 读取口径（T0026）

实现：`crates/hgis-data/src/gdal.rs`（`feature = "gdal"`，默认不编译），打包脚本 `packaging/build_gdal_xcframework.sh`、校验脚本 `packaging/check_gdal.sh`，测试样例 `tests/data/fixtures/filegdb/test3005.gdb`（取自 GDAL autotest 数据，MIT/X 许可，BC Albers EPSG:3005，约 320 KB）。

> 目标：以**静态内置 GDAL**（不依赖系统 GDAL、不依赖 Homebrew）提供 FileGDB（OpenFileGDB 驱动）与 GeoTIFF 等格式的兼容读取路径，并作为纯 Rust 读取实现（`gpkg` / `shp` / `geojson` / `csv` / `raster::GeoTiff`）的交叉验证基准。

## 1. 依赖与版本约束

| crate | 版本 | 作用 |
| --- | --- | --- |
| `gdal` | `0.19`（optional） | 安全封装：`Dataset` / `Layer` / `Feature` / `RasterBand` 等 |
| `gdal-sys` | `0.12`（optional，启用 `bundled`） | 预生成绑定（GDAL 3.12）+ `links = "gdal"` |
| `gdal-src` | `0.3.0+3.12.1`（optional） | 内置 GDAL 3.12.1 源码，CMake 静态编译 |
| `proj-sys` | `0.27`（`hgis-geom` 统一降级） | `gdal-src` 要求 `^0.27`，且 `links = "proj"` 全图只能存在一个版本 |
| `rusqlite` | `0.37`（`hgis-data` 统一降级） | `proj-sys 0.27` 要求 `libsqlite3-sys >=0.28,<0.36`，而 `links = "sqlite3"` 全图只能存在一个版本 |

`hgis-data` 特性声明：

```toml
[features]
gdal = ["dep:gdal", "dep:gdal-sys", "dep:gdal-src", "gdal-sys/bundled"]
```

启用的 GDAL 驱动（`gdal-src` 特性）：`driver_openfilegdb`、`driver_gtiff`、`driver_geojson`、`driver_shape`、`driver_flatgeobuf`、`driver_csv`、`driver_mem`、`driver_vrt`。构建时设置 `CMAKE_BUILD_PARALLEL_LEVEL` 为 CPU 核数以并行编译；`libgdal.a`（debug，约 509 MB）与 PROJ 静态库由 cargo 缓存，仅首次构建耗时较长。

> 版本统一说明：将 `hgis-geom` 的 `proj-sys` 从 `0.28` 降到 `0.27` 后内置 PROJ 为 9.6.2，因此 `hgis-geom` 的版本断言由“包含 9.9”调整为“主版本 >= 9 且次版本 >= 6”；`hgis-data` 的 `rusqlite` 从 `0.44` 降到 `0.37`，GPKG 相关 SQL 用法与测试全部兼容（`gpkg` 71 项库测试通过）。

## 2. 打包与校验脚本

### 2.1 `packaging/build_gdal_xcframework.sh [debug|release]`

1. `cargo build -p hgis-data --features gdal [--release]` 触发 `gdal-src` 静态编译；
2. 定位 `target/<profile>/build/gdal-src-*/out*/lib/libgdal.a` 与 `gdal-src` 源码头文件（`gcore/ogr/osr/port/alg/cpl` 的 `.h`，共 172 个），复制到 `build/gdal/{lib,include}`；
3. 若存在 `xcodebuild`，执行 `xcodebuild -create-xcframework -library build/gdal/lib/libgdal.a -headers build/gdal/include -output build/gdal/HGISGDAL.xcframework`（当前为 `macos-arm64` 切片）；失败或无 `xcodebuild` 时保留静态库与头文件目录；
4. 写入 `build/gdal/manifest.txt`（`gdal_src`、`profile`、`libgdal_bytes`、`headers`、`built_at`）。

`build/` 已被 `.gitignore` 忽略，产物不入库。

### 2.2 `packaging/check_gdal.sh`

1. 构建 `hgis-data`（`feature = "gdal"`），确认存在 `libgdal.a` 且 `ar t` 可列出目标文件，并确认仓库未配置外部 `GDAL_LIB_DIR` / `GDAL_INCLUDE_DIR`；
2. `cargo test -p hgis-data --features gdal --no-run` 后用 `otool -L` 检查测试二进制**不动态依赖** `libgdal`（静态链接）；
3. 运行 `fgdb` 与 `gdal_` 过滤的测试（共 4 项），输出 `check_gdal: OK`。

验证命令（backlog T0026）：

```bash
./packaging/check_gdal.sh && cargo test -p hgis-data --features gdal fgdb
```

## 3. 运行时与驱动探测

- `gdal_version()`：`GDALVersionInfo("--version")` 摘要；
- `gdal_release_name()`：`GDALVersionInfo("RELEASE_NAME")` 版本号（如 `3.12.1`）；
- `driver_names()`：已注册驱动短名（排序）；
- `has_driver(name)`：驱动是否可用。
- 错误统一映射为 `DataError::Gdal(String)`（`From<DataError> for HgisError` 归入 `InvalidInput`）。

## 4. 矢量数据集（`GdalVectorDataset`）

### 4.1 API

```rust
use hgis_data::gdal::GdalVectorDataset;
use hgis_geom::Extent;

let dataset = GdalVectorDataset::open("test.gdb")?;
println!("driver = {}", dataset.driver_name());           // "OpenFileGDB"
for info in dataset.layers()? {
    println!("{}: {} 要素, {}, {:?}, {:?}", info.name, info.feature_count, info.geometry_type, info.crs, info.extent);
}
let data = dataset.read_layer(0)?;                         // GdalLayerData { info, features }
let filtered = dataset.read_layer_filtered(0, Some(Extent::new(min_x, min_y, max_x, max_y)?))?;
let by_name = dataset.read_layer_by_name("图层名")?;
```

- 打开：`open(path)`（GDAL 自动选择驱动）、`open_with_driver(driver, path)`（`DatasetOptions.allowed_drivers` + `GDAL_OF_VECTOR | GDAL_OF_VERBOSE_ERROR`，驱动不匹配时报 `Gdal` 错误）；
- 元数据：`path()`、`driver_name()`、`layer_count()`、`layer_names()`、`layer_info(index)`、`layers()`、`layer_info_by_name(name)`；
- 要素：`read_layer(index)`、`read_layer_by_name(name)`、`read_layer_filtered(index, Option<Extent>)`（矩形空间过滤由 OGR 驱动下推：`set_spatial_filter_rect`，`info` 仍按未过滤图层计算）。

### 4.2 元数据结构

- `GdalLayerInfo { name, feature_count, geometry_type, crs, epsg, extent, fields }`：
  - `feature_count`：`OGR_L_GetFeatureCount(force=1)`；
  - `geometry_type`：`OGRwkbGeometryType` 名称（`Point` / `LineString` / `Polygon` / `3D Polygon` / `Unknown` 等）；
  - `crs` / `epsg`：优先 `SpatialRef::auth_name() == "EPSG"` 且 `auth_code > 0` → `Some("EPSG:{code}")` + `Some(code)`；否则 `crs` 为 WKT（`to_wkt`）且 `epsg = None`；无空间参考时均为 `None`；
  - `extent`：`try_get_extent()` 的 `OGREnvelope { MinX, MinY, MaxX, MaxY }`，无几何/不可得时为 `None`；
  - `fields`：`GdalFieldInfo { name, field_type, nullable, width, precision }`，`field_type` 为 OGR 字段类型名（`String`、`Integer`、`Integer64`、`Real`、`Date`、`DateTime` 等）。
- `GdalFeature { fid, geometry_type, wkb, geometry, attributes }`：
  - `fid = feature.fid()`（驱动未提供时为 `None`）；
  - `geometry_type` 为 OGR 几何类型名；`wkb` 为 `Geometry::wkb()` 导出的标准 WKB 字节；
  - `geometry` 使用 `gpkg::parse_wkb` 解析为 `hgis_geom::Geometry`（Z/M 降级二维，空点/空几何为 `None`，解析失败为 `None`）；
  - `attributes` 与 `info.fields` 顺序一致，空值（OGR null）为 `Scalar::Null`。
- 属性值到 `Scalar` 的映射：

| OGR FieldValue | `Scalar` |
| --- | --- |
| `IntegerValue(i32)` | `Int32` |
| `Integer64Value(i64)` | `Int64` |
| `RealValue(f64)` | `Float64` |
| `StringValue(String)` | `Utf8` |
| `DateValue` / `DateTimeValue` | `Utf8`（`Display` 文本） |
| `IntegerListValue` / `Integer64ListValue` / `RealListValue` | `Utf8`（逗号连接） |
| `StringListValue` | `Utf8`（逗号连接） |
| OGR null | `Null` |

## 5. 栅格数据集（`GdalRaster`）

```rust
use hgis_data::gdal::GdalRaster;
use hgis_data::RasterWindow;

let raster = GdalRaster::open("dem.tif")?;
let info = raster.info()?;                   // GdalRasterInfo
let tile = raster.read_window(RasterWindow::new(0, 0, 512, 512))?;  // RasterTile
```

- `GdalRasterInfo { width, height, bands, data_type, transform, crs, epsg, nodata, driver, block_size }`：
  - `transform`：`Dataset::geo_transform()` 的 GDAL 六参数转为本仓库 `GeoTransform::from_gdal`；
  - `data_type`：首波段 `band_type()` 映射（`UInt8/Int8/UInt16/Int16/UInt32/Int32/Float32/Float64`，`Int64/UInt64/Unknown` 报 `UnsupportedRaster`）；
  - `crs/epsg`：`Dataset::spatial_ref()`（EPSG 归一化，否则 WKT；无空间参考时回退 `Dataset::projection()`）；
  - `nodata`：首波段 `no_data_value()`；`block_size`：首波段 `block_size()`；`driver`：驱动短名；
- `read_window(window)`：窗口自动裁剪到图像范围（完全越界返回 0×0 空瓦片）；逐波段 `read_as::<f64>` 读取后按**波段交错、行优先**写入 `RasterData::from_f64_values(data_type, …)`，返回 `RasterTile`（含首波段 NoData）；多波段要求波段数据类型一致（与 `info().data_type` 对齐）。

## 6. 测试与样例

测试位于 `crates/hgis-data/src/gdal.rs` 的 `#[cfg(test)] mod tests`（因 GDAL 全局状态，测试以互斥锁串行化），共 4 项：

1. `gdal_bundled_runtime_and_drivers`：版本 >= 3、`OpenFileGDB/GTiff/GeoJSON/ESRI Shapefile/FlatGeobuf/CSV/MEM/VRT` 驱动存在、`driver_names()` 排序、不存在驱动返回 false；
2. `fgdb_reads_layers_schema_crs_and_geometries`：打开 `tests/data/fixtures/filegdb/test3005.gdb`，验证驱动 `OpenFileGDB`、图层枚举、`feature_count >= 1`、`epsg = 3005` / `crs = "EPSG:3005"`、字段非空、范围有限、要素数与 `feature_count` 一致、属性长度与字段数一致、几何 WKB 可解析为 `Geometry`、按名称读取与按索引一致、缺失图层报 `Gdal` 错误；
3. `fgdb_spatial_filter_and_error_paths`：全范围过滤 = 全量；首几何包络过滤命中且不超过全量；外部范围过滤为空；`open_with_driver("OpenFileGDB")` 成功、以 `GTiff` 打开矢量失败；缺失/非法文件、越界图层索引、缺失图层名报 `Gdal` 错误；
4. `gdal_raster_reads_geotiff_and_matches_pure_rust_geotiff`：用内置 GTiff 驱动写出 6×4×2 Float32 GeoTIFF（地理变换 `[100,2,0,200,0,-2]`、EPSG:32650、NoData -9999），验证 `GdalRaster` 元数据、全图/部分窗口/越界裁剪/外部窗口读取，并与纯 Rust `GeoTiff::open` + `read_window` 的元数据与样本逐项交叉验证；缺失/非法文件报 `Gdal` 错误。

测试命令：

```bash
./packaging/check_gdal.sh
cargo test -p hgis-data --features gdal fgdb
cargo test -p hgis-data --features gdal gdal_
```

## 7. 限制与说明

- 仅只读使用；OpenFileGDB 驱动本身不支持写入；
- 内置 GDAL 仅启用上述驱动（不含 SQLite/GPKG/网络类驱动）；如后续需要更多驱动，在 `hgis-data/Cargo.toml` 的 `gdal-src` 特性中追加 `driver_*` 后重新构建；
- 空间过滤仅提供矩形下推封装；属性 SQL 过滤可由调用方在 `GdalLayerData` 之上用现有 `Predicate` 处理，暂未封装 `SetAttributeFilter`；
- `xcframework` 目前只包含当前构建架构（arm64 macOS）；通用二进制（arm64 + x86_64）需在对应架构分别构建后用 `lipo` 合并再打包；
- 首次构建内置 GDAL 需要 CMake、C++ 编译器与约数分钟时间（`gdal-src` 源码随 cargo 缓存）；后续增量构建为秒级；`check_gdal.sh` 使用 debug 构建产物（约 509 MB 静态库），不入库。
