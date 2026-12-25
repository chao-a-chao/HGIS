# HGIS · macOS 原生 ArcMap 复刻（暂定名）
简体中文 | [English](README.en.md)

> 目标：在 macOS（Apple Silicon 优先）上完整复刻 **ArcMap 10.8.2** 的功能面 —— 制图、编辑、地理处理、空间分析扩展、三维、脚本自动化 —— 并且做到原生质感、GPU 渲染、大数据的流畅交互。

## 为什么是现在

- Esri 已于 **2026-03-01 正式退役 ArcGIS Desktop（ArcMap / ArcCatalog / ArcScene / ArcGlobe）**，但大量存量工程、教材、行业流程仍依赖 ArcMap 的工作流与工具语义。
- 开源侧 **RustGIS**（opengeos，Apache-2.0）验证了「纯 Rust 引擎 + 命令注册表 + 单一可执行文件」这条路的可行性，但它定位是轻量桌面 GIS：egui 界面、没有完整 PROJ、编辑较浅、三维只是轻量展示、没有应用内 Python 窗口。
- macOS 上一直没有「ArcMap 级」的原生替代品：QGIS 可用但非原生、启动与交互偏重；ArcGIS Pro 只有 Windows。

## 核心结论（TL;DR）

| 维度 | 决策 |
| --- | --- |
| 架构 | **Rust 核心引擎（分层 workspace）+ SwiftUI/AppKit 原生外壳 + Metal 渲染**，通过 UniFFI 桥接 |
| 为什么不是纯 Rust UI | 原生质感、磨砂玻璃、输入法/触控板/系统集成只有 SwiftUI/AppKit 能做到；Rust 负责全部重计算 |
| 为什么不是 Tauri/Web | WebGL 渲染千万级要素、内存与印刷级导出都打不过 Metal；且 UI 非原生 |
| 渲染 | 自研 **wgpu（Metal 后端）场景编译器**：分块 LOD + 屏幕空间简化 + 实例化符号 + SDF 文字 + GPU 栅格拉伸；统一 DisplayList 输出到 Metal / PDF / SVG |
| 数据 | **GeoArrow 列式内存模型**；原生快路径（SHP/GPKG/GeoJSON/Parquet/GeoTIFF/LAS/瓦片）+ **GDAL 兼容层**覆盖 200+ 格式；**完整 PROJ**（含 CGCS2000、高斯-克吕格、地方坐标系、垂直 CRS） |
| 编辑 | 命令式事务 + 统一 Undo/Redo + 捕捉/拓扑/COGO/线性参考 + 自研 **分支版本化**（SQLite/PostGIS 多用户） |
| 地理处理 | 工具定义 DSL + DAG 执行引擎；UI / CLI / ModelBuilder / Python / MCP / AI 共用同一套命令；**嵌入 CPython + arcpy 兼容层** |
| 路线 | Phase 0 底座 → Phase 1 制图 MVP → Phase 2 编辑+核心 GP → Phase 3 扩展模块全量 → Phase 4 企业级与 1.0 |
| 诚实边界 | MXD 二进制不做直接读写（提供迁移器）；ArcObjects/.NET Add-in 不兼容；SDE 协议不兼容（用 PostGIS 替代）；FGDB 写入为长期实验项 |

## 文档导航

| 文档 | 内容 |
| --- | --- |
| [docs/01-功能梳理.md](docs/01-功能梳理.md) | ArcMap 10.8.2 全功能清单（16 个模块、~1,000+ 工具）、逐项实现方案、难度与优先级、非目标、RustGIS 对照 |
| [docs/02-技术路线.md](docs/02-技术路线.md) | 总体架构、技术选型与理由、渲染/数据/编辑/GP/FFI 子系统设计、性能工程、里程碑、团队、风险与合规 |
| [docs/03-开发计划.md](docs/03-开发计划.md) | 执行版计划：193 个任务 / 46 Epic / 5 阶段、依赖与关键路径、单任务协议、定时任务编排、细化流程、阶段门禁 |
| [docs/14-开源许可证与治理方案.md](docs/14-开源许可证与治理方案.md) | 许可证方案（源码开放/非商业 + 商业双许可）、贡献审核机制、赞助与商业授权边界 |
| [docs/15-新人贡献指南.md](docs/15-新人贡献指南.md) | 从 0 到第一个 PR：环境准备、仓库地图、最小验证命令、常见问题 FAQ |
| [docs/16-GitHub社区配置与Good-First-Issues.md](docs/16-GitHub社区配置与Good-First-Issues.md) | 标签体系、Project 看板、12 个入门任务清单与 Issue 正文模板 |
| [docs/17-可扩展架构与长期演进规划.md](docs/17-可扩展架构与长期演进规划.md) | 可扩展架构设计、9 个稳定端口、扩展点矩阵、P0–P4 演进路线与治理门禁 |
| [docs/18-团队任务分配与代码质量把控.md](docs/18-团队任务分配与代码质量把控.md) | 角色职责、近期任务分配（按角色/backlog）、DoD、评审清单与带教成长路径 |
| [docs/19-点线面基础绘制口径.md](docs/19-点线面基础绘制口径.md) | 图元绘制（实例化点、GPU 线扩展、earcut 面带洞、解析 AA）的 API、着色器口径、测试与基准 |
| [docs/20-引擎会话与事件口径.md](docs/20-引擎会话与事件口径.md) | 引擎 Session/Project、EngineEvent、状态快照与事件重放（T0040）；契约见 [docs/adr/0001](docs/adr/0001-engine-command-event-undo.md) |
| [docs/21-命令注册表与命令总线口径.md](docs/21-命令注册表与命令总线口径.md) | 命令 ID、参数 schema、注册表、同步/异步命令总线、确认标记、取消与进度（T0041） |
| [docs/22-UndoRedo事务框架口径.md](docs/22-UndoRedo事务框架口径.md) | 嵌套事务、逆事件、Undo/Redo 双栈、容量/内存上限、合并规则与事件通知（T0042） |
| [docs/23-引擎桥接与状态Store口径.md](docs/23-引擎桥接与状态Store口径.md) | 引擎 FFI 桥接（Engine/事件回调/DTO）、Swift 类型封装、@Observable 状态 Store、事件投影与命令调用辅助（T0043） |
| [docs/24-LOD四叉树几何瓦片口径.md](docs/24-LOD四叉树几何瓦片口径.md) | LOD 四叉树几何瓦片：瓦片划分/裁剪/简化、后台构建、父子回退、LRU 与磁盘缓存（T0034） |
| [docs/25-栅格渲染口径.md](docs/25-栅格渲染口径.md) | 栅格渲染：瓦片纹理上传与 mipmap、拉伸 LUT、波段组合占位、按需加载与缓存预算（T0035） |
| [docs/26-文字SDF图集口径.md](docs/26-文字SDF图集口径.md) | 文字 SDF 图集：cosmic-text 整形、swash 光栅化、SDF 生成、图集打包/LRU、中英文混排与旋转缩放抗锯齿（T0036） |
| [docs/27-渲染调度与性能HUD口径.md](docs/27-渲染调度与性能HUD口径.md) | 渲染调度与性能 HUD：脏标记、按需渲染、帧预算/降级、后台预取预测与队列、帧率/批次/显存 HUD 与 Instruments 验收（T0037） |
| [plan/backlog.yaml](plan/backlog.yaml) | 机器可读任务清单（唯一事实来源，含 deliverable / acceptance / verify / deps / status） |
| [plan/progress.md](plan/progress.md) | 进度看板（由 `ruby plan/tools/plan.rb board` 生成） |
| [plan/automation-prompt.md](plan/automation-prompt.md) | 定时任务提示词与细化模式说明 |

## 计划中的代码结构

```
HGIS/
├── crates/                     # Rust workspace（严格单向分层，xtask layering check 强制）
│   ├── hgis-geom/              # L0 坐标、几何、测地、投影（PROJ）
│   ├── hgis-data/              # L1 数据模型、格式 provider、栅格、索引、SQL
│   ├── hgis-map/               # L2 图层、符号、标注、布局、瓦片
│   ├── hgis-analysis/          # L2 矢量/栅格/网络/3D/地统计算法
│   ├── hgis-render/            # L3 场景编译、LOD、wgpu 渲染器、DisplayList
│   ├── hgis-gp/                # L4 工具注册表、执行引擎、ModelBuilder
│   ├── hgis-engine/            # L5 Session、命令、Undo、版本、事件
│   ├── hgis-ffi/               # UniFFI 导出
│   ├── hgis-cli/ hgis-mcp/ hgis-python/
├── apps/HGIS/                  # SwiftUI + AppKit 应用
├── xtask/  tests/  docs/  packaging/
```

## 开源许可、贡献与商业授权

> **说明**：本项目采用「源码开放 / Source-Available + 商业授权」双许可模式，而非 OSI 定义的宽松开源许可——源码公开可读、非商业使用免费、欢迎社区 PR，但**任何商业用途须事先取得作者书面授权**，且**所有合并必须经作者本人审核批准**。

| 事项 | 说明 | 文档 |
| --- | --- | --- |
| 社区许可 | **PolyForm Noncommercial License 1.0.0**：仅限非商业用途；分发须保留许可与 `Required Notice` | [LICENSE](LICENSE) · [NOTICE](NOTICE) |
| 商业授权 | 企业内部使用、SaaS、客户交付、商业集成、收费培训咨询、OEM 再分发等须事先取得作者书面商业许可 | [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md) |
| 贡献与 CLA | 欢迎 Issue/PR；贡献者保留著作权并按 **CLA v1.0** 授予作者含商业再许可的许可；须 DCO `Signed-off-by`，经作者审核才能合并 | [CONTRIBUTING.md](CONTRIBUTING.md) · [CLA.md](CLA.md) · [CONTRIBUTORS.md](CONTRIBUTORS.md) |
| 新人入门 | 30 分钟跑起环境并完成第一个 PR；从 `good first issue` 入门任务开始 | [docs/15](docs/15-新人贡献指南.md) · [docs/16](docs/16-GitHub社区配置与Good-First-Issues.md) · `./scripts/bootstrap.sh` |
| 治理与审核 | 作者保留最终决策、合并、发布、许可、商标与路线图控制权；`CODEOWNERS` 全路径归作者，`main` 受分支保护 | [GOVERNANCE.md](GOVERNANCE.md) |
| 赞助 | 欢迎赞助（GitHub Sponsors 等），用于开发与基础设施；**赞助不包含商业授权、控制权或 SLA** | [SPONSORS.md](SPONSORS.md) |
| 方案总览 | 方案对比、权限边界矩阵、GitHub 强制配置、风险与执行清单 | [docs/14-开源许可证与治理方案.md](docs/14-开源许可证与治理方案.md) |

**权限边界一句话**：任何人都可以阅读、非商业使用、提交 PR 与赞助；但**只有作者能合并、发布、改变许可/路线图与授予商业授权**。

## 下一步

执行计划已就绪：`plan/backlog.yaml`（193 任务）→ `ruby plan/tools/plan.rb next` 取任务 → 按 `plan/automation-prompt.md` 跑定时任务。每个阶段结束有验收门禁（见 `docs/03-开发计划.md` 第 8 节）。
