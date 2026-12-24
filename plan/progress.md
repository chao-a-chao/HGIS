# HGIS 进度看板

> 本文件由 `ruby plan/tools/plan.rb board` 从 `plan/backlog.yaml` 生成，请勿手工编辑。
> 最近生成：2026-12-24 10:57（Asia/Shanghai）

## 总进度

| 指标 | 数值 |
| --- | --- |
| 任务总数 | 193 |
| 已完成 | 20（10.4%） |
| 进行中 | 0 |
| 待验收 | 0 |
| 阻塞 | 0 |
| 当前可执行 | 14 |

## 分阶段进度

| 阶段 | 名称 | 总数 | 完成 | 进行中 | 阻塞 | 待验收 | 完成率 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| P0 | 底座打通 | 43 | 20 | 0 | 0 | 0 | 46.5% |
| P1 | 制图 MVP | 57 | 0 | 0 | 0 | 0 | 0.0% |
| P2 | 编辑 + 核心地理处理 | 45 | 0 | 0 | 0 | 0 | 0.0% |
| P3 | 扩展模块全量 | 28 | 0 | 0 | 0 | 0 | 0.0% |
| P4 | 企业级 + 1.0 | 20 | 0 | 0 | 0 | 0 | 0.0% |

## 当前可执行（前 12 个）

| ID | 阶段 | 任务 | 大小 | 验证 |
| --- | --- | --- | --- | --- |
| T0027 | P0 | 属性表分页与排序下推 | M | `cargo test -p hgis-data table` |
| T0028 | P0 | 空间索引与磁盘缓存 | M | `cargo test -p hgis-data index` |
| T0030 | P0 | wgpu 初始化与 NSView/CAMetalLayer 嵌入 | L | `xcodebuild build && 手工运行 HGIS` |
| T0040 | P0 | Session/Project 模型与事件 | M | `cargo test -p hgis-engine session` |
| T0050 | P0 | 主窗口与停靠系统 | M | `xcodebuild test + 手工验收` |
| T0062 | P0 | 脏数据回归集 | M | `cargo test -p hgis-data dirty` |
| T1081 | P1 | 地理配准 v1 | L | `集成测试` |
| T1090 | P1 | Shapefile 写出 | M | `cargo test -p hgis-data shp_write` |
| T1091 | P1 | GeoPackage 写出 | L | `cargo test -p hgis-data gpkg_write` |
| T1092 | P1 | GeoJSON/CSV 与 KML/GPX 写出 | M | `cargo test -p hgis-data write_formats` |
| T1093 | P1 | Excel/DXF/GML/Parquet 读取 | M | `cargo test -p hgis-data extra_formats` |
| T2044 | P2 | 栅格数据管理 | M | `cargo test -p hgis-analysis raster_mgmt` |

## 最近完成

- T0026 GDAL 兼容层打包与 FileGDB 读取（2026-12-24）
- T0025 GeoTIFF 读取与概览金字塔（2026-12-24）
- T0024 GeoJSON 与 CSV 流式读取（2026-12-24）
- T0023 GeoPackage 读取（2026-12-24）
- T0022 Shapefile 读取（2026-12-24）
- T0021 DataProvider 抽象与扫描接口（2026-12-24）
- T0020 GeoArrow 要素模型与 FeatureCollection（2026-12-24）
- T0015 中国坐标系测试集与校验（2026-12-24）
- T0014 测地量算（2026-12-24）
- T0013 动态投影变换管线（2026-12-24）
- T0012 CRS 类型与解析（2026-12-24）
- T0011 PROJ 构建与链接（2026-12-24）
- T0010 hgis-geom 几何与范围基础（2026-12-24）
- T0007 打包脚本 v0（2026-12-23）
- T0006 测试与基准框架（2026-12-24）
- T0005 hgis-core 基础设施（2026-12-23）
- T0004 UniFFI 桥接打通（2026-12-23）
- T0003 SwiftUI 应用壳与 xcodebuild CI（2026-12-23）
- T0002 xtask CI 与分层检查（2026-12-23）
- T0001 初始化 Cargo workspace 与分层 crate 骨架（2026-12-23）

## 阶段 Epic 概览

- **E00 工程与协作底座**：7/7
- **E01 几何与坐标**：6/6
- **E02 数据层 MVP**：7/9
- **E03 渲染底座**：0/8
- **E04 引擎与桥接**：0/4
- **E05 应用壳 MVP**：0/5
- **E06 验证与基准**：0/4
- **E10 工程与地图文档**：0/7
- **E11 符号系统**：0/12
- **E12 标注与注记**：0/5
- **E13 属性表与选择**：0/6
- **E14 布局与导出**：0/10
- **E15 底图与栅格显示**：0/4
- **E16 测量与辅助工具**：0/4
- **E17 数据写出与导入**：0/5
- **E18 性能打磨与验收**：0/4
- **E20 编辑基础**：0/8
- **E21 高级编辑**：0/5
- **E22 地理处理框架**：0/6
- **E23 工具箱 · Analysis**：0/4
- **E24 工具箱 · Data Management**：0/5
- **E25 工具箱 · Conversion 与 Editing**：0/3
- **E26 ModelBuilder**：0/4
- **E27 Python 与 arcpy**：0/5
- **E28 CLI 与 MCP**：0/2
- **E29 验收与性能**：0/3
- **E30 Spatial Analyst 基础**（待细化）：0/4
- **E31 Spatial Analyst 表面/水文/距离/密度/插值**（待细化）：0/6
- **E32 影像分析**（待细化）：0/2
- **E33 三维基础**（待细化）：0/3
- **E34 3D 分析与 ArcScene/ArcGlobe**（待细化）：0/3
- **E35 Network Analyst**（待细化）：0/3
- **E36 Geostatistical Analyst**（待细化）：0/2
- **E37 Spatial Statistics**（待细化）：0/2
- **E38 线性参考与地理编码**（待细化）：0/2
- **E39 扩展验收**（待细化）：0/1
- **E40 分支版本化**（待细化）：0/3
- **E41 企业数据库**（待细化）：0/2
- **E42 归档、复制与离线**（待细化）：0/2
- **E43 发布、切片与服务**（待细化）：0/2
- **E44 迁移器**（待细化）：0/2
- **E45 插件体系**（待细化）：0/2
- **E46 长尾扩展**（待细化）：0/2
- **E47 AI 助手与调度**（待细化）：0/2
- **E48 打磨**（待细化）：0/2
- **E49 1.0 发布**（待细化）：0/1
