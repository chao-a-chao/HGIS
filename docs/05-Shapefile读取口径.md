# 05 · Shapefile 读取口径（T0022）

实现：`crates/hgis-data/src/shp/`（`mod.rs` 主流程、`shape.rs` `.shp/.shx` 解析、`dbf.rs` 属性表、`encoding.rs` 编码探测、`prj.rs` 坐标系、`loss.rs` 损失通知、`provider.rs` DataProvider 适配）。

## 1. 文件发现

- `read_shapefile(path)` 的 `path` 可为 `.shp` / `.dbf` 路径，或省略扩展名的**基础路径**；
- 同目录按同主文件名查找 `.shp` / `.dbf` / `.shx` / `.prj` / `.cpg`，扩展名匹配**大小写不敏感**（`ROADS.SHP` 可用 `roads.shp` 打开）；
- 至少需要 `.shp` 或 `.dbf` 之一，否则返回 `DataError::InvalidShapefile`；
- 缺少 `.dbf` → 仅几何（无属性字段）；缺少 `.shp` → 仅属性（几何全空，几何类型按 `Point`）；均记录对应 `LossKind`。

## 2. 几何类型映射

| Shapefile 类型（代码） | 解析结果 | 说明 |
| --- | --- | --- |
| Null（0） | `None`（空值几何） | 不记录通知 |
| Point（1）/ PointZ（11）/ PointM（21） | `Point` | Z/M 解析校验后降级为二维 |
| PolyLine（3）/ PolyLineZ（13）/ PolyLineM（23） | 单分片 `LineString`，多分片 `MultiLineString` | 全层有任一分片记录则输出 `MultiLineString`（单分片提升） |
| Polygon（5）/ PolygonZ（15）/ PolygonM（25） | 单面 `Polygon`，多面 `MultiPolygon` | 全层有任一多面记录则输出 `MultiPolygon`（单面提升） |
| MultiPoint（8）/ MultiPointZ（18）/ MultiPointM（28） | `MultiPoint` | |
| MultiPatch（31） | `None` + `UnsupportedShapeType` | 暂不支持 |

- 文件头几何类型与记录类型不一致时，以**全部有效记录的实际几何**决定图层类型；
- 跨几何族（如 Point 与 LineString 混合）的个别记录置空并记录 `GeometryTypeMismatch`；
- 坐标必须有限，出现 NaN/Inf 时该记录几何置空并记录 `InvalidGeometry`。

## 3. 环识别与修复（Polygon）

- 环未闭合时自动补首点；空环跳过；均记录 `GeometryRepair`；
- 按 shoelace 有向面积判定：面积为负（顺时针）为外环，面积为正（逆时针）为洞环（Shapefile 规范）；
- 若所有环均非顺时针（脏数据）：全部按外环处理并记录 `GeometryRepair`；
- 洞环归属：取包含洞环首点（外包框 + 射线法点在环内）且面积最小的外环；
- 无法归属的洞环按独立外环处理并记录 `GeometryRepair`；
- 分片偏移（Parts）非法（越界、非单调、首项非 0、空分片）：裁剪/修正后继续解析并记录 `GeometryRepair`。

## 4. Z / M 维度

- 完整解析 PointZ/PointM、PolyLineZ/M、PolygonZ/M、MultiPointZ/M 的 Z/M 段并校验长度；
- 当前几何模型为二维，Z/M 不进入 `Geometry`：每层只要有记录带 Z/M，就产生一条 `DroppedZM` 通知（消息含记录数）；
- Z 数组截断：保留 XY 几何并记录 `TruncatedRecord`；M 段为可选段，缺失不报截断；
- PointZ 末尾可选的 M 值存在与否均兼容。

## 5. DBF 字段与取值

字段类型映射（所有字段可空）：

| DBF 类型 | 模型类型 | 取值规则 |
| --- | --- | --- |
| `C` | `Utf8` | 去尾部空格/NUL；全空白为 `""`；解码失败以 `U+FFFD` 替换并记录 `EncodingLoss` |
| `N`（小数位 0） | `Int64` | 去首尾空白；空白 → `Null`；`***` 溢出占位 → `Null` + `NumericOverflow`；非整数/越界 → `Null` + `InvalidFieldValue`/`NumericOverflow` |
| `N`（小数位 > 0）、`F` | `Float64` | 空白 → `Null`；解析失败/非有限 → `Null` + 通知 |
| `L` | `Bool` | `T/Y` → `true`，`F/N` → `false`，`?`/空白 → `Null`，其他 → `Null` + `InvalidFieldValue` |
| `D` | `Utf8` | 8 位数字 → `YYYY-MM-DD`；空白或全 `0` → `Null`；非法日期（含日历校验，如 2 月 30 日）→ `Null` + `InvalidDate` |
| `I` | `Int32` | 4 字节小端整数 |
| `B` / `O` | `Float64` | 8 字节小端双精度 |
| `Y` | `Float64` | 8 字节小端整数 ÷ 10000 |
| 其他（`M`/`G`/`T`/`@` 等） | `Utf8` | 按原始文本读取，并在表级记录一次 `UnsupportedFieldType` |

- 字段名：去首尾空白；为空 → `field_{i}`（`RenamedField`）；等于几何字段名 `geometry` → `geometry_1`（`RenamedField`）；重复 → 追加 `_2`、`_3`…（`DuplicateFieldName`）；
- 已删除记录（删除标记 `*`）：对应几何与属性一并跳过，汇总记录一条 `DeletedRecord`；
- 要素 ID（fid）为 0 基行号。

## 6. 编码探测（优先级从高到低）

1. 调用方显式指定 `ShapefileOptions { encoding: Some(..) }` → `EncodingSource::Override`；
2. `.cpg` 文件（大小写/空格/下划线/连字符不敏感：`UTF-8`/`UTF8`/`65001`、`GBK`/`GB2312`/`GB18030`/`CP936`/`936`、`Big5`/`CP950`、`Shift-JIS`/`CP932`、`EUC-KR`/`CP949`、`CP1252`/`Latin1` 等）→ `Cpg`；无法识别的 `.cpg` 记录 `EncodingFallback` 并继续后续判定；
3. DBF 头部语言驱动 ID（LDID：`0x4D`/`0x7A`→GBK，`0x4F`/`0x78`→Big5，`0x7B`→Shift-JIS，`0x4E`/`0x79`→EUC-KR 等）→ `Ldid`；未识别记录 `EncodingFallback`；
4. 内容嗅探（采样前 64 条未删除记录的文本字段原始字节，最多 64 KiB）：合法 UTF-8 → `Utf8Sniff`；可按 GBK 严格解码 → `GbkSniff`；
5. 以上均失败 → Windows-1252 回退并记录 `EncodingFallback`。

## 7. 记录对齐与脏数据容错

- SHP 记录数与 DBF 记录数不一致：按**较大者**对齐（缺失几何为空值、缺失属性为全 `Null`），记录一条 `RecordCountMismatch`；
- SHP 记录截断（内容超出文件尾）：该记录几何置空、记录一条 `TruncatedRecord`，停止解析后续记录；
- SHP 记录头内容长度 ≤ 0：记录 `InvalidRecordHeader` 并停止；
- 头部文件长度声明与实际不一致：`FileLengthMismatch`，按实际字节读取；
- 版本号异常：`InvalidHeader`，继续读取；
- 头部/记录中的非法几何类型代码：`UnsupportedShapeType`，几何置空；
- 计数过大/负值/溢出：先做长度与溢出校验，不分配内存，记录 `InvalidGeometry`/`TruncatedRecord`；
- SHX：文件码错误或记录数与 SHP 不一致 → `ShxMismatch`（忽略索引，不影响主读取）；尾部残字节 → `TruncatedRecord`；
- DBF 头部不足 32 字节：忽略全部属性并记录 `TruncatedDbfHeader`，几何仍可读；头部长度/记录长度/字段描述异常：记录 `InvalidHeader`/`TruncatedDbfHeader` 并尽量解析；记录区不足声明数：只读取完整记录并记录 `TruncatedDbfRecord`；
- `.prj` 缺失 → `MissingPrj`；解析失败 → `CrsParseFailed`（坐标系为空，不影响要素读取）；
- 任何异常均不 panic，损失统一通过 `ShapefileLayer::loss_notices()` 暴露（`LossNotice { kind, record, field, message }`）。

## 8. CRS 归一化

- `.prj` 经 `hgis_geom::Crs::parse_prj` 解析；
- `crs_string` 优先 `EPSG:xxxx`；无权威代码的 ESRI WKT 对常见地理坐标系做有限识别（WGS84→4326、CGCS2000→4490、Krassowsky→4214、IAU76→4610），否则保留 PROJ 字符串/WKT；
- 要素集合的 CRS 字段写入该归一化字符串。

## 9. API 速查

```rust
use hgis_data::shp::{read_shapefile, read_shapefile_with, ShapefileOptions, TextEncoding};
use hgis_data::shp::{ShapefileProvider, LossKind};

let layer = read_shapefile("roads.shp")?;          // 或基础路径 "roads"
let layer = read_shapefile_with("roads.shp", &ShapefileOptions {
    encoding: Some(TextEncoding::Gbk),
})?;
let features = layer.collection();                  // FeatureCollection（几何 + 属性 + fid + CRS）
let notices = layer.loss_notices();                 // 损失通知
let crs = layer.crs_string();                       // 归一化 CRS 定义

let provider = ShapefileProvider::open("roads.shp")?; // 接入 DataProvider 扫描接口
```
