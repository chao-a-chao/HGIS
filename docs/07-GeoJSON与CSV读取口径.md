# 07 · GeoJSON 与 CSV 读取口径（T0024）

实现：`crates/hgis-data/src/geojson/`（`reader.rs` 字节级 JSON 流式解析与 Schema 推断、`provider.rs` 流式 Provider）、`crates/hgis-data/src/csv/`（`reader.rs` 编码解码/CSV 记录读取/类型推断、`provider.rs` 流式 Provider），共用 `crates/hgis-data/src/provider/streaming.rs` 的扫描内核（过滤、字段裁剪、limit、取消、进度、统计）。

> 依赖说明：离线 registry 缓存中没有 `simd-json` / `csv` crate，本实现使用已缓存的 `serde_json`（逐要素解析，`preserve_order` 保留属性顺序）+ 自研字节级流式分词器与 RFC 4180 CSV 状态机；对外语义与流式内存特性不受影响。

## 1. 通用流式扫描语义（`provider/streaming.rs`）

- `scan` 按需从文件逐行拉取，内存占用受批次大小约束；批次内行序与源文件一致；
- bbox：按几何外包矩形相交过滤，空值/空几何不匹配；
- 属性谓词：Rust 侧按与 `InMemoryProvider` 相同的 SQL 式空值语义求值（`Predicate::matches_attributes`）；
- 字段裁剪：只输出请求的属性列（按请求顺序），几何与要素 ID 始终保留；未裁剪时输出全部字段；
- limit：过滤后生效，达到上限即停止读取源文件；`limit = 0` 不读取任何行；
- 取消：扫描前、批次间、逐行读取中触发均返回 `Err(DataError::Cancelled)` 并结束流；
- 进度：每产出一批 `finished = false`，结束/取消/出错时 `finished = true`，`total_rows = None`；
- 统计：`StreamScanStats { rows_scanned, rows_matched, rows_emitted, batches_emitted, invalid_geometries, lossy_rows, cancelled }`，未消费完即丢弃流时 `last_stats` 保持 `None`；
- 校验失败（批次大小 0、非法字段/谓词）时流只产出一个 `Err`。

## 2. GeoJSON / NDJSON

### 2.1 输入形式与流式解析

- 支持 **FeatureCollection**（`features` 数组逐要素流式读取，不把整个数组读入内存）、**NDJSON**（多个顶层 Feature / FeatureCollection / 数组依次读取）、顶层单 Feature、要素数组、裸几何对象；
- 顶层对象的 `crs` 成员在读取头部时解析；`features` 之后的成员继续跳过/解析，保证完整消费对象；
- 文件为 UTF-8，可带 UTF-8 BOM（自动去除）；非法 JSON / 结构错误返回 `DataError::InvalidGeoJson`；
- 坐标仅取前两个分量（Z/M 忽略，降级二维）；`geometry: null` 为空值几何；
- 几何支持 Point / LineString / Polygon / MultiPoint / MultiLineString / MultiPolygon / GeometryCollection（子几何同质时压平为对应 Multi，混合类型报错）；Point 的 `coordinates` 为 `[]` 或 `null` 时视为空值几何。

### 2.2 Schema 推断（前 N 个要素，默认 1000，`GeoJsonOptions::sample_size`）

- 属性字段顺序按首次出现顺序保留（`serde_json` 启用 `preserve_order`）；
- 属性类型：`null` 忽略；`true/false` → Bool；整数值（含 u64 ≤ i64::MAX）→ Int64；其他数值 → Float64；字符串、数组、对象 → Utf8（数组/对象序列化为 JSON 文本）；
- 合并规则：同类型保持；Int64 + Float64 → Float64；其他冲突 → Utf8；抽样中全为 `null` 的字段 → Utf8；
- 字段名：空名 → `field_{i}`；`geometry` → `geometry_1`；重名追加 `_2`、`_3`…（均记录警告，最多 100 条）；原属性键单独保存用于取值；
- 几何类型：取抽样中首个几何的族（点/线/面）；同族出现任一 Multi 则提升为 Multi 类型（单几何自动包装）；出现跨族几何时保留首族类型，其余几何置空并记录警告；
- 无任何几何（全空/空集合）→ `Point`。

### 2.3 要素转换

- fid：`id` 为整数时取其值，否则取 0 基行号；
- 几何：按 Schema 几何类型归一化（同族单/多互转），跨族/非法时几何置空，计入 `invalid_geometries`（整层读取写入 `warnings`）；
- 属性：按推断类型转换，无法转换时置空并计入 `lossy_rows`；Utf8 列将数值/布尔转为文本（数值转字符串、`true/false`）；
- CRS：存在 `crs` 成员时归一化 `urn:ogc:def:crs:EPSG::4490`、`EPSG:4326`、`OGC CRS84` 等为 `EPSG:xxxx`；无法识别则 `None` + 警告；无 `crs` 成员时按 RFC 7946 取 `EPSG:4326`。

### 2.4 API

```rust
use hgis_data::{read_geojson, GeoJsonOptions, GeoJsonProvider, DataProvider, ScanRequest, ScanFilter};

let layer = read_geojson("roads.geojson")?;            // 整层读取（抽样 + 逐要素读取）
let layer = read_geojson_with(path, &GeoJsonOptions::new().with_sample_size(500))?;

let provider = GeoJsonProvider::open("big.ndjson")?;    // 仅抽样推断 Schema
assert_eq!(provider.crs(), Some("EPSG:4326"));
assert_eq!(provider.extent(), None);                    // 流式模式不预扫描整个文件
assert_eq!(provider.row_count(), None);
let stream = provider.scan(ScanRequest::new(ScanFilter::new()).with_batch_size(4096));
```

## 3. CSV

### 3.1 编码与 BOM

- BOM 优先：`EF BB BF` → UTF-8（去除 BOM）；`FF FE` → UTF-16LE；`FE FF` → UTF-16BE；
- 无 BOM 时使用显式指定编码（`CsvOptions::with_encoding(CsvEncoding::Gbk)` 等），缺省 UTF-8；
- 非 UTF-8 编码经 `encoding_rs` 增量解码为 UTF-8（UTF-16 / GBK / Big5 / Shift_JIS / EUC-KR / Windows-1252）；
- 非法字节序列以 `U+FFFD` 替换并记录警告（计入 `lossy_rows`）。

### 3.2 分隔符与记录

- 分隔符自动探测：首行引号外 `,`、`\t`、`;`、`|` 中出现次数最多者，全为 0 时用 `,`；可用 `with_delimiter(b';')` 覆盖；
- RFC 4180：引号字段、`""` 转义为 `"`、字段内可含换行、CRLF / LF / CR 行尾；空行跳过；
- 引号字段未闭合 → `DataError::InvalidCsv`；
- 表头：首行作为字段名（`has_header = false` 时列名为 `column_1`、`column_2`…，首行作为数据）；
- 表头清洗：去首尾空白；空名 → `column_{i}`；`geometry` → `geometry_1`；重名追加 `_2`、`_3`…（均记录警告）；
- 行字段数：少于表头 → 缺失单元格为 `Null`；多于表头 → 多余字段忽略并计入 `lossy_rows`。

### 3.3 类型推断（前 N 行，默认 1000，`CsvOptions::sample_size`）

- 空单元格（或全空白）忽略；
- `true` / `false`（大小写不敏感）→ Bool；
- 整数语法（可选 `+/-` + 纯数字）：**前导零且长度 > 1 保持文本**（如 `00123`、`007` 为 Utf8）；`0`、`-0` 为 Int64；超出 i64 范围转 Float64；
- 含 `.`、`e`、`E` 且可解析为有限值 → Float64（`NaN`/`inf` 视为文本）；
- 其余 → Utf8；
- 合并规则：同类型保持；Int64 + Float64 → Float64；其他冲突 → Utf8（Utf8 粘性）；抽样全空列 → Utf8；
- 取值：按最终列类型解析，空单元格为 `Null`；解析失败置空并计入 `lossy_rows`；Utf8 列保留原始文本（含前导零与空白外字符）。

### 3.4 几何、fid 与 Provider

- CSV 不含几何：Schema 几何类型固定为 `Point`，所有行几何为空值；`crs` / `extent` / `row_count` 均为 `None`；
- fid 为 0 基数据行号（跳过表头后）；
- `CsvProvider` 与 `GeoJsonProvider` 同样为惰性流式扫描，支持 bbox（无几何时全部不匹配）、谓词、字段裁剪、limit、取消、进度与 `last_stats`。

### 3.5 API

```rust
use hgis_data::{read_csv, CsvEncoding, CsvOptions, CsvProvider};

let layer = read_csv("points.csv")?;
let layer = read_csv_with(
    "gbk.csv",
    &CsvOptions::new()
        .with_encoding(CsvEncoding::Gbk)
        .with_delimiter(b';')
        .with_has_header(true)
        .with_sample_size(500),
)?;
let provider = CsvProvider::open("big.csv")?;
```
