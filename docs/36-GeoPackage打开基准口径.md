# 36 · GeoPackage 打开基准口径（T0061）

> 任务：T0061「500MB GeoPackage 打开基准」（M，依赖 T0023、T0033）。
> 交付：基准脚本与报告（打开、首屏、属性分页）。
> 验收：首屏 < 2s；无 UI 阻塞。
> 验证：`cargo xtask bench gpkg`。

## 1. 组成

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-bench/src/gpkg.rs` | 确定性合成 500MB 级 GeoPackage（GPB 点几何 + R-tree + 384B 描述文本）、数据集复用/元数据、打开/首屏/属性分页/UI 心跳测量、JSON/Markdown 报告 |
| `crates/hgis-bench/src/main.rs` | CLI：`hgis-bench gpkg [--out PATH] [--dataset-dir DIR] [--seed N] [--features N] [--text-bytes N] [--min-size-mb N] [--page-size N] [--pages N]` |
| `xtask/src/main.rs` | `cargo xtask bench gpkg` 调用 `cargo run --release -p hgis-bench -- gpkg`；`bench`、`bench p0` 行为不变 |
| `hgis-data` | 打开与扫描全部复用 `GeoPackage` / `GeoPackageProvider`（R-tree 下推、键集分页、字段裁剪），不依赖 `hgis-engine`（保持 hgis-bench L4 分层） |

## 2. 数据集口径

| 项 | 默认值 |
| --- | --- |
| 种子 | `0x4847_4953_5047_0001`（`--seed` 可覆盖） |
| 要素数 | 1,000,000 个点要素（`--features` 可覆盖） |
| 范围 | `[73, 18, 135, 54]`（EPSG:4326 经纬度） |
| 坐标 | SplitMix64 均匀分布 + 抖动，`fid` 从 1 连续递增 |
| 字段 | `fid`（INTEGER PRIMARY KEY）、`geom`（GPB 点几何，带 bbox）、`name`（`feature-00000001`）、`category`（6 类循环）、`value`（REAL）、`description`（384B 确定性 ASCII，`--text-bytes` 可覆盖） |
| 索引 | `rtree_points_geom` R-tree 虚表，与要素表逐行对应 |
| 元数据 | `gpkg_spatial_ref_sys`（EPSG:4326）、`gpkg_contents`（图层名 `points`、范围、srs）、`gpkg_geometry_columns`（POINT） |
| 大小目标 | ≥ 500 MiB（默认配置约 550+ MiB；`--min-size-mb` 可调整，报告给出 `meets_size_target`） |
| 校验和 | FNV-1a 64：配置（种子/要素数/文本字节数/范围）与全部行内容（fid、坐标位模式、类别、value 位模式、描述文本）；相同配置下逐位一致 |
| 复用 | 数据集目录包含 `points.gpkg` 与 `metadata.json`；配置/图层一致且文件大小匹配时直接复用，否则先写 `points.gpkg.tmp` 再原子替换 |
| 生成优化 | 单事务 + 预编译插入语句 + R-tree 虚表插入；`journal_mode=OFF / synchronous=OFF` 仅用于合成阶段 |

默认数据集目录：`target/bench-results/gpkg-dataset/`；可缩小规模用于调试：

```bash
cargo run --release -p hgis-bench -- gpkg --features 20000 --text-bytes 64 --min-size-mb 0
```

## 3. 测量与判定

所有测量在后台工作线程执行；调用方“UI 线程”按 2ms 间隔心跳，记录心跳最大间隔（停顿），因此既能测耗时也能验证 I/O 不阻塞 UI 事件循环。

| 项目 | 做法 | 判定 |
| --- | --- | --- |
| 打开 | `GeoPackage::open` + `layers()` 元数据快路径，重复 7 轮；记录首轮冷启动与统计（平均/P50/P95/最大） | 仅报告 |
| 首屏 | 每轮：`open` + `layers()` + 定位 `points` + `plan`（bbox + 字段裁剪）→ 确认使用 R-tree → 扫描首屏第一批（默认 200 要素，视口 `[110, 32, 122, 40]`，字段 `name, category, value`）；重复 5 轮 | **P95 < 2000ms**（硬阈值，`<` 严格） |
| 属性分页 | 无 bbox，字段裁剪 `name, category, value`，`ScanRequest::with_batch_size(page_size)`；对批次流连续取 10 页（每页 200 行），逐页计时 | 仅报告（每页耗时平均/P50/P95/最大） |
| UI 无阻塞 | 打开 + 首屏 + 属性分页全部在后台线程执行；主线程心跳记录最大停顿 | **最大停顿 ≤ 100ms**（超预算即 `blocked = true`） |
| 数据集大小 | 文件字节数（`metadata.json` 记录） | `size_bytes >= min_size_bytes`（默认 500MiB） |

- 分位数采用 nearest-rank（确定性，与 P0 基准一致）；
- 总体 `meets_target = meets_size_target && first_screen.meets_target && !ui_blocking.blocked`；
- CLI 退出码：达标 0，失败或未达标 1；由 `cargo xtask bench gpkg` 透传。

## 4. 报告

`cargo xtask bench gpkg` 默认写出：

- `target/bench-results/gpkg-report.json`（schema `hgis.gpkg-bench.v1`）：数据集摘要（路径、种子、要素数、文本字节数、范围、校验和、文件大小、大小判定、是否复用/生成耗时）、打开（冷启动 + 统计）、首屏（视口、字段、返回要素数、统计、预算、判定）、属性分页（页大小、页数、行数、字段、统计）、UI 心跳（间隔、次数、后台耗时、最大停顿、预算、是否阻塞）、环境（OS/架构/CPU/逻辑核）；
- `target/bench-results/gpkg-report.md`：同内容的人类可读摘要与结论。

CLI 选项：

```bash
cargo xtask bench gpkg
cargo run --release -p hgis-bench -- gpkg --out target/bench-results/custom.json
```

## 5. 边界与说明

- 本基准验证的是 **数据层打开/首屏/属性分页 + 后台线程不阻塞 UI 心跳**；不启动 SwiftUI/Metal 窗口，首屏不含 GPU 绘制与文字布局；
- “首屏”结束于第一批要素经 `GeoPackageProvider` 解析完成（含 R-tree 查询、GPB 几何解析与字段裁剪），与 ArcMap 首屏加载首批可见要素的口径一致；
- 属性分页与首屏共用字段裁剪（排除 384B `description`），采用 `fid > ? ORDER BY fid LIMIT page_size` 键集分页；
- UI 心跳为基准进程内主线程测量：后台线程完成实际 I/O 时主线程按 2ms 间隔 tick，最大停顿超过 100ms 即判定阻塞；不含 SwiftUI 应用壳调度；
- 首次运行需生成约 500MB 数据集（耗时不计入阈值）；之后复用已有文件，测量可重复；
- 互联网/外部依赖：无（SQLite 由 `rusqlite` bundled 静态提供，与 `hgis-data` 同版本）。