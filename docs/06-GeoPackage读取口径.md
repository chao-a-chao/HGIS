# 06 · GeoPackage 读取口径（T0023）

实现：`crates/hgis-data/src/gpkg/`（`mod.rs` 连接/元数据/整层读取、`gpb.rs` GPB + WKB 解析、`provider.rs` DataProvider 下推扫描、`tests.rs` 测试）。

## 1. 打开与只读

- `GeoPackage::open(path)` 以 `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` 打开，并设置 `PRAGMA query_only = ON`，写语句一律被 SQLite 拒绝；
- 只读连接兼容 WAL 模式（存在 `-wal` 时读取最新已提交数据，不产生新写入）；
- 文件不存在或缺少 `gpkg_contents` 表 → `DataError::InvalidGeoPackage`；
- `layers()` 只读取元数据表（`gpkg_contents`、`gpkg_geometry_columns`、`gpkg_spatial_ref_sys`、`PRAGMA table_info`、`sqlite_master`），不扫描要素表；仅当声明几何类型为 `GEOMETRY`/未知时才探测首条非空几何以确定类型（`LIMIT 1`）。

## 2. 图层枚举与 Schema

- 只枚举 `gpkg_contents.data_type = 'features'` 的图层，按 `table_name` 排序；
- 缺少 `gpkg_geometry_columns` 记录的要素图层视为损坏 → `DataError::InvalidGeoPackage`；
- `layer(name)` 可按 `table_name` 或 `identifier` 查找；
- 几何列名取 `gpkg_geometry_columns.column_name`；属性字段取 `PRAGMA table_info` 并排除几何列；
- fid 列：若表存在**单列整型主键**则作为 fid 列，否则使用 `rowid`；fid 列不进入属性字段；
- 字段名清洗：等于 `geometry` 时重命名为 `geometry_1`，重复名追加 `_2`、`_3`…；
- 字段类型按 SQLite 声明类型（大写包含匹配）映射：

| 声明类型包含 | 模型类型 |
| --- | --- |
| `BOOL` | `Bool` |
| `INT` | `Int64` |
| `REAL` / `FLOA` / `DOUB` / `DEC` / `NUM` | `Float64` |
| `BLOB` / `BIN` | `Binary` |
| 其他 / 空 | `Utf8` |

- 取值适配：声明类型与实际存储类型不符时置 `Null`（整层读取时计入 `warnings`，扫描时静默置 `Null`）；SQLite 整数可无损提升为浮点，浮点为整数且无小数部分时按 `Int64` 读取；`BOOL` 接受 `0/1` 与 `'true'/'false'`；`DATE/DATETIME` 按文本读出；`Utf8` 列遇非法 UTF-8 以 `U+FFFD` 替换；
- CRS：`gpkg_spatial_ref_sys` 中 `organization = 'EPSG'` 且 `organization_coordsys_id > 0` → `EPSG:{code}`；srs_id 4326 兜底 `EPSG:4326`；srs_id ≤ 0 或未知 → `None`；
- 范围（extent）取 `gpkg_contents.min_x/min_y/max_x/max_y`（四值齐全且合法时）；
- `has_rtree`：存在 `rtree_<table>_<geom>` 表（或视图）为真。

## 3. 几何解析（GPB / WKB）

- GPB 头部：魔数 `GP`、版本、flags（bit0 字节序，bit1–3 包络指示，bit4 空几何，bit5 扩展类型不支持）、4 字节 SRS ID；
- 包络指示：0 无包络、1 为 XY 32 字节、2/3 为 XYZ/XYM 48 字节、4 为 XYZM 64 字节；顺序 `minx, maxx, miny, maxy`，非法包络（非有限或 min > max）忽略为 `None`；
- 空几何标志或 `POINT(NaN, NaN)` → 几何为 `None`；线/面中出现 NaN/Inf 坐标 → 该几何解析失败；
- WKB 支持类型 1–7（Point/LineString/Polygon/MultiPoint/MultiLineString/MultiPolygon/GeometryCollection），支持大端/小端、ISO 1000/2000/3000 维度后缀与 EWKB Z/M/SRID 标志；Z/M 校验长度后降级为二维，`has_z/has_m` 标记实际出现的维度；
- 空 LineString / 空 Polygon（0 环）/ 空 Multi* 保留为空几何（非 `None`）；
- GeometryCollection：子几何同质时压平为对应 Multi 类型；混合类型报 `DataError::InvalidGeometry`；空集合压平为空 `MultiPoint`；
- 几何按图层声明的几何类型归一化：单/多同族互转（如 `Polygon` → `MultiPolygon`），跨族（如 Point 写入 Polygon 图层）或解析失败 → 几何置空并记录警告（`read_layer`）或计入 `invalid_geometries`（扫描）。

## 4. 整层读取与下推扫描

- `read_layer(name)`：全字段、无过滤、按 fid 排序的 eager 读取，返回 `GeoPackageLayerData { info, collection, warnings }`；
- `GeoPackageProvider` 实现 `DataProvider`：
  - `schema`/`extent`/`crs` 来自元数据，`row_count()` 返回 `None`（不执行 `COUNT(*)`）；
  - `plan(&ScanFilter)` 返回 `GpkgScanPlan { uses_rtree, bbox_filter, predicate_filter, field_pruning, projected_fields, limit }`；
  - 每次 `scan` 打开独立只读连接，按 `fid > ? ORDER BY fid LIMIT batch_size` 键集分页（`next_fid` 初值 `i64::MIN`），避免大偏移；
- bbox 下推：存在 R-tree 且带 bbox 时 `JOIN rtree_<table>_<geom> r ON fid = r.id`，SQL 边界按 `|v|.max(1.0) * 1e-6` 外扩以抵消 R-tree 的 float32 舍入，Rust 侧再做精确外包框相交（与 `InMemoryProvider` 语义一致）；无几何或空几何的行在带 bbox 时跳过；
- 范围剪枝：`gpkg_contents` 范围与 bbox 不相交时整层不查询（`rows_fetched = 0`，`used_rtree = false`）；
- 属性谓词：Rust 侧用 `Predicate` 对页内行求值，语义与 `InMemoryProvider` 完全一致（空值比较、NaN、数值提升、And/Or/Not）；
- 字段裁剪：SQL 只读取输出列与谓词引用列，输出列按请求顺序取下标；未请求裁剪时输出全部属性列；
- limit：过滤后生效，达到上限即停止扫描与分页；`limit = 0` 不查询、不产出批次；
- 取消：扫描前、批次间、进度回调中触发均返回 `Err(DataError::Cancelled)` 并结束流；
- 进度：每批回调 `ScanProgress`（`total_rows = None`），结束/取消/出错时回调 `finished = true`；
- 统计：`last_stats()` 返回 `GpkgScanStats { pages, rows_fetched, rows_matched, rows_emitted, batches_emitted, fields_projected, used_rtree, invalid_geometries, cancelled }`，扫描进行中为 `None`。

## 5. API 速查

```rust
use hgis_data::{GeoPackage, GeoPackageProvider, ScanFilter, ScanRequest};

let gpkg = GeoPackage::open("data.gpkg")?;
let layers = gpkg.layers()?;                 // 仅元数据
let data = gpkg.read_layer("roads")?;        // 整层读取（含 warnings）

let provider = GeoPackageProvider::open("data.gpkg", "roads")?;
let filter = ScanFilter::new()
    .with_bbox(bbox)
    .with_predicate(predicate)
    .with_fields(["name", "type"])
    .with_limit(1000);
let plan = provider.plan(&filter)?;          // uses_rtree 等
let stream = provider.scan(ScanRequest::new(filter).with_batch_size(4096));
```
