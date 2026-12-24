# 16 · GitHub 社区配置与 Good First Issues 模板

> 本文档配套脚本与数据：
> - 清单（机器可读，含完整 Issue 正文）：[plan/good-first-issues.json](../plan/good-first-issues.json)
> - 自动创建标签 / Issue / Project 的脚本：[scripts/github_bootstrap.py](../scripts/github_bootstrap.py)
> - 新人贡献指南：[docs/15-新人贡献指南.md](15-新人贡献指南.md)
> - 治理与权限：[GOVERNANCE.md](../GOVERNANCE.md) · [CONTRIBUTING.md](../CONTRIBUTING.md) · [CLA.md](../CLA.md)

## 1. 标签体系

| 标签 | 颜色 | 含义 |
| --- | --- | --- |
| `good first issue` | `#7057ff` | 适合首次贡献者的入门任务（约 1–3 小时，需作者审核合并） |
| `help wanted` | `#008672` | 欢迎社区协助的任务 |
| `area/core` | `#1f883d` | 核心：错误/配置/取消令牌/内存预算/日志 |
| `area/geom` | `#1f883d` | 几何：坐标系、测地、投影、单位 |
| `area/data` | `#1f883d` | 数据：Shapefile/GeoPackage/GeoJSON/CSV/GeoTIFF/属性表/索引 |
| `area/render` | `#1f883d` | 渲染：wgpu 画布、相机、绘制管线、LOD |
| `area/swift` | `#1f883d` | macOS 应用壳：SwiftUI/AppKit/UniFFI 桥接 |
| `area/cli` | `#1f883d` | 命令行工具 hgis-cli |
| `area/docs` | `#1f883d` | 文档、示例、翻译与口径说明 |
| `area/devx` | `#1f883d` | 开发体验：脚本、CI、工具链 |
| `area/gdal` | `#1f883d` | GDAL 兼容层与打包 |
| `difficulty/easy` | `#c5def5` | 入门难度：约 1–3 小时，无需深厚领域背景 |
| `difficulty/medium` | `#fbca04` | 中等难度：约半天，需要熟悉对应模块 |
| `difficulty/hard` | `#d93f0b` | 高难度：跨模块或需要设计评审 |
| `commercial` | `#5319e7` | 商业授权 / 公司 CLA / 机构赞助咨询 |

默认标签 `bug`、`enhancement`、`question` 等保留用于 Issue 模板。

## 2. GitHub 侧配置步骤

### 2.1 一键同步标签与入门 Issue

```bash
# 预演（不修改远端）
python3 scripts/github_bootstrap.py --dry-run

# 只创建/补齐标签
python3 scripts/github_bootstrap.py --labels-only

# 只创建清单中的 Issue（已存在同名 Issue 会跳过，幂等）
python3 scripts/github_bootstrap.py --issues-only

# 全部执行（标签 + Issue + 尝试创建 Project）
python3 scripts/github_bootstrap.py
```

脚本依赖已登录的 `gh` CLI，对 `chao-a-chao/HGIS` 有 write 权限即可；标签/Issue 创建使用仓库 `repo` 权限；创建 Project 需要 `project` 权限。

### 2.1.1 同步团队任务 Issue（docs/18 §2.1）

```bash
# 预演
python3 scripts/github_sync_tasks.py --dry-run

# 创建/补齐标签（area/engine、area/gp）、里程碑（P0 底座打通 / P1 制图 MVP）与 13 个任务 Issue
python3 scripts/github_sync_tasks.py

# 需要直接指派给某人时（默认不指派，留 help wanted 等待认领）
python3 scripts/github_sync_tasks.py --assignee <github-username>
```

数据源 `plan/team-task-issues.json`，按 Issue 标题幂等去重；已创建的任务 Issue 为 #13–#25（映射见 docs/18 §2.1）。

### 2.2 Project 看板

创建 GitHub Projects（v2）Board，建议列：

`Backlog（待认领）` → `Ready（可开工，验收明确）` → `In Progress（认领中）` → `Review（PR 审核中）` → `Done（已合并）`

方式 A（推荐，网页）：仓库 → Projects → New project → Board → 命名“HGIS 开发看板”；在 Workflows 中开启“Item added to project”“Item closed”“Pull request merged”自动流转。

方式 B（gh CLI，需要 project 权限）：

```bash
gh auth refresh -s project
gh project create --owner chao-a-chao --title "HGIS 开发看板"
# 之后在网页把 Issues 批量加入 Project，并添加自定义字段 Area / Difficulty / Estimate
```

> 说明：当前仓库 token 若只有 `repo` 权限，脚本会跳过 Project 并给出手动步骤；不影响标签与 Issue 创建。看板是辅助视图，**合并审核仍由 `main` 分支 Ruleset + CODEOWNERS 强制**（见 docs/14 第 4 节），看板本身不改变权限。

### 2.3 讨论区与其他建议

- 开启 GitHub Discussions（Announcements / Ideas / Q&A / Show and tell），引导使用问答到 Discussions、缺陷到 Issues；
- Labels 之外可加 Milestone（如 `v0.1`、`Phase 0 底座`），与 [plan/backlog.yaml](../plan/backlog.yaml) 的阶段对齐；
- 对每个新 Issue 至少打上 `area/*` 与 `difficulty/*` 之一，方便新人筛选。

## 3. Good First Issues 清单

以下 12 个任务均为**独立、低风险、验收明确**的入门任务，Issue 正文已包含背景、任务范围、参考文件、验收标准与验证命令。创建后可直接在 GitHub Issues 用 `label:"good first issue"` 查看。

| # | 标题 | 标签 | 预计 |
| --- | --- | --- | --- |
| 1 | [docs] 添加英文版 README（README.en.md） | `good first issue` `area/docs` `difficulty/easy` | 1–2h |
| 2 | [examples] 为 hgis-data 添加 read_formats 示例程序 | `good first issue` `area/data` `difficulty/easy` | 1–2h |
| 3 | [cli] 为 hgis-cli 增加 --help / --version 输出与单元测试 | `good first issue` `area/cli` `difficulty/easy` | 1–2h |
| 4 | [test] raster: 增加 Deflate / LZW 压缩 GeoTIFF 读取测试 | `good first issue` `area/data` `difficulty/medium` | 3–6h |
| 5 | [test] table: 补充空表、二进制列排序与布尔 nulls_first 边界测试 | `good first issue` `area/data` `difficulty/easy` | 1–2h |
| 6 | [test] index: 为 .hgisindex 缓存解析增加损坏输入边界测试 | `good first issue` `area/data` `difficulty/medium` | 3–6h |
| 7 | [bench] data: 为 raster / table / index 增加 criterion 基准 | `help wanted` `area/data` `difficulty/medium` | 3–6h |
| 8 | [render] canvas: 增加离屏清屏像素读回测试（wgpu offscreen texture） | `good first issue` `area/render` `difficulty/medium` | 3–6h |
| 9 | [swift] 设置页展示版本、许可与项目链接 | `good first issue` `area/swift` `difficulty/easy` | 1–2h |
| 10 | [geom] 为测地/单位换算补充确定性属性测试 | `good first issue` `area/geom` `difficulty/easy` | 1–2h |
| 11 | [core] 为 MemoryBudget 增加并发预留学生测试/压力测试 | `good first issue` `area/core` `difficulty/easy` | 1–2h |
| 12 | [devx] 添加文档链接检查脚本 scripts/check_doc_links.sh | `good first issue` `area/devx` `difficulty/easy` | 1–2h |

## 4. Issue 正文模板（完整清单）

> 数据来源：`plan/good-first-issues.json`。脚本会按以下正文创建 GitHub Issue；维护者新增入门任务时，请同步更新 JSON 与本文档。

### 4.1 [docs] 添加英文版 README（README.en.md）

**标签：** `good first issue` `area/docs` `difficulty/easy`

## 背景

项目目前只有中文 README，国际开发者（Rust / GIS / macOS 社区）阅读门槛较高。需要一份与中文版信息一致的英文 README，方便海外贡献者了解项目定位、当前状态、构建方式与许可边界。

## 任务内容

- 新增 `README.en.md`，翻译 `README.md` 的核心内容：项目目标、为什么是现在、核心结论、文档导航、代码结构、开源许可/贡献/商业授权摘要、下一步；
- 在 `README.md` 顶部与 `README.en.md` 顶部互相添加语言切换链接；
- 命令、路径、许可证名称（PolyForm Noncommercial 1.0.0）必须与仓库实际一致，不要翻译命令或路径；
- 保持与中文版同步维护：在中文 README 需要更新时一并更新英文版（后续 PR 由贡献者/作者共同维护）。

## 参考位置

- `README.md`
- `LICENSE`
- `COMMERCIAL-LICENSE.md`
- `docs/14-开源许可证与治理方案.md`

## 验收标准

- [ ] 英文表达清晰、无机器翻译痕迹，技术术语（CRS / wgpu / UniFFI / CLA / source-available）使用准确；
- [ ] 所有相对链接在 GitHub 上可点击且目标存在；
- [ ] 不修改代码、不改变许可与治理条款的实质含义（许可/商业授权边界以中文法律文件为准，可在英文版注明）。

## 验证命令

```bash
# 可选：本地检查 Markdown 链接（无需代码改动）
git diff --stat
# 若无代码变更，CI 的 Rust/Swift 检查应保持通过
cargo xtask ci
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.2 [examples] 为 hgis-data 添加 read_formats 示例程序

**标签：** `good first issue` `area/data` `difficulty/easy`

## 背景

`hgis-data` 已支持 Shapefile、GeoPackage、GeoJSON、CSV、GeoTIFF 等格式，但新人缺少可以直接运行的端到端示例。请添加一个命令行示例，按扩展名读取文件并打印摘要信息。

## 任务内容

- 新增 `crates/hgis-data/examples/read_formats.rs`，用法：`cargo run -p hgis-data --example read_formats -- <path>`；
- 按扩展名分发：`.geojson`/`.json` 用 `read_geojson`，`.csv` 用 `read_csv`，`.shp` 用 `read_shapefile`，`.gpkg` 用 `GeoPackage::open` + 图层枚举，`.tif`/`.tiff` 用 `GeoTiff::open`；
- 打印格式、Schema 字段、要素/图层数量、CRS、extent 等关键元数据（不同格式按可用信息打印，缺失时打印 `—`）；
- 错误输入（文件不存在/未知扩展名）返回非零退出码并给出清晰错误信息；
- 在示例文件顶部写清编译运行命令，可直接作为 docs 示例引用。

## 参考位置

- `crates/hgis-data/src/lib.rs`
- `crates/hgis-data/src/geojson/mod.rs`
- `crates/hgis-data/src/csv/mod.rs`
- `crates/hgis-data/src/shp/mod.rs`
- `crates/hgis-data/src/gpkg/mod.rs`
- `crates/hgis-data/src/raster/geotiff.rs`

## 验收标准

- [ ] `cargo run -p hgis-data --example read_formats -- <某测试 GeoJSON/CSV/Shapefile/GeoPackage/GeoTIFF>` 可运行并输出摘要；
- [ ] 至少选择一个仓库内可生成的格式（可临时生成或使用 `/tmp` 下文件）验证成功路径与失败路径；
- [ ] 不修改库公开 API；不引入新的第三方依赖；
- [ ] 代码通过 `cargo fmt` 与 `cargo clippy --workspace --all-targets -- -D warnings`。

## 验证命令

```bash
cargo run -p hgis-data --example read_formats -- <file>
cargo fmt --all -- --check
cargo clippy -p hgis-data --all-targets -- -D warnings
cargo test -p hgis-data
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.3 [cli] 为 hgis-cli 增加 --help / --version 输出与单元测试

**标签：** `good first issue` `area/cli` `difficulty/easy`

## 背景

`hgis-cli` 目前只是占位入口（打印版本与层信息后退出），缺少标准的 `--help` / `--version` 处理，也没有测试。希望用零新增依赖的方式补齐基础命令行行为，为后续子命令（T2080）打底。

## 任务内容

- 支持 `hgis-cli --help` / `-h`：打印用法、版本、可用子命令占位（例如 info/version，可暂未实现并明确提示）；
- 支持 `hgis-cli --version` / `-V`：打印 `hgis-cli <版本>`；
- 无参数运行：打印帮助或保持现有占位提示（选择一种并在测试中固定）；
- 未知参数：输出错误与用法到 stderr，并以非零码退出；
- 在 `main.rs` 中拆分可测试的 `run(args) -> Result<(), String>` 或等价函数，并补充 `#[cfg(test)]` 单元测试覆盖 help/version/未知参数/无参数。

## 参考位置

- `crates/hgis-cli/src/main.rs`
- `crates/hgis-cli/Cargo.toml`

## 验收标准

- [ ] 不引入 clap 等新依赖（保持二进制轻量，后续统一 CLI 方案前先用 std 实现）；
- [ ] `cargo test -p hgis-cli` 通过，且 `cargo run -p hgis-cli -- --version`、`--help` 输出符合预期；
- [ ] 通过 workspace fmt/clippy 检查。

## 验证命令

```bash
cargo test -p hgis-cli
cargo run -p hgis-cli -- --version
cargo run -p hgis-cli -- --help
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.4 [test] raster: 增加 Deflate / LZW 压缩 GeoTIFF 读取测试

**标签：** `good first issue` `area/data` `difficulty/medium`

## 背景

`hgis-data::raster` 的测试夹具目前只构造未压缩 TIFF，压缩解码依赖 `tiff 0.11` crate 的能力但未被测试覆盖。请补充压缩 GeoTIFF（Deflate 与 LZW）的读写/解码测试，防止升级依赖或修改分块读取逻辑时回归。

## 任务内容

- 在 `crates/hgis-data/src/raster/tests.rs` 中增加测试，构造带地理标签的压缩 GeoTIFF（至少 Deflate 与 LZW 各一，可复用 `tiff::encoder` 或扩展现有测试构建器以写入压缩数据）；
- 验证 `GeoTiff::open` 的元数据（宽高/波段/地理变换/CRS/NoData）与按窗口读取的像素值正确；
- 验证分块/条带跨越边界读取与缓存统计正常；
- 如 `tiff` 编码器 API 不便于写 GeoTIFF 标签，可在测试中手工拼装压缩块或使用最小 TIFF 写出器，但需保持测试可读、不引入大体积二进制夹具入库。

## 参考位置

- `crates/hgis-data/src/raster/tests.rs`
- `crates/hgis-data/src/raster/geotiff.rs`
- `crates/hgis-data/Cargo.toml`

## 验收标准

- [ ] `cargo test -p hgis-data raster` 全部通过，新增压缩测试确实走过解码路径（不是退回未压缩）；
- [ ] 不新增 crate 依赖（`tiff` 已启用默认压缩特性）；
- [ ] 通过 fmt/clippy。

## 验证命令

```bash
cargo test -p hgis-data raster
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.5 [test] table: 补充空表、二进制列排序与布尔 nulls_first 边界测试

**标签：** `good first issue` `area/data` `difficulty/easy`

## 背景

`hgis-data::table` 已有 7 项测试覆盖主要路径，但一些边界组合尚未锁定：空表查询/分页、二进制列（Binary）与多列排序中的空值位置、布尔列 nulls_first/nulls_last、极大页码/零页大小校验、`sorted_indices` 缓存清理等。

## 任务内容

- 在 `crates/hgis-data/src/table/tests.rs` 补充以下测试（可拆分为多个 `#[test]`，测试名包含 `table` 便于过滤）：
- 空表（0 行）查询：`total_rows=0`、`page_count=0`、`rows` 为空、`page(5,10)` 不 panic；
- Binary 列（`FieldType::Binary` + `Column::Binary(BinaryArray::from_bytes(...))`）升/降序与空值先后规则；
- 布尔列 `nulls_first` 与 `nulls_last` 在升/降序下的完整顺序断言；
- 多列排序（如 flag + binary + score）混合空值时的确定顺序；
- `TableQuery::offset()` 在 `page_size=0` 与溢出时返回 `InvalidRequest`，`Table::page(usize::MAX, 2)` 报错。

## 参考位置

- `crates/hgis-data/src/table/tests.rs`
- `crates/hgis-data/src/table/mod.rs`
- `crates/hgis-data/src/model/column.rs`

## 验收标准

- [ ] 仅新增测试（如发现 bug 请先开 Issue 或在 PR 说明并修复，同时保留回归测试）；
- [ ] `cargo test -p hgis-data table` 全部通过；
- [ ] 测试不依赖时间/随机数，结果确定。

## 验证命令

```bash
cargo test -p hgis-data table
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.6 [test] index: 为 .hgisindex 缓存解析增加损坏输入边界测试

**标签：** `good first issue` `area/data` `difficulty/medium`

## 背景

`hgis-data::index` 的缓存读取对魔数/版本/校验和/指纹/结构/长度都做了防御性校验，但现有测试主要覆盖整文件篡改与截断。请针对解析器的边界分支补充测试，确保损坏缓存始终返回 `None` 并由 `SpatialIndex::open_or_build` 自动重建。

## 任务内容

- 在 `crates/hgis-data/src/index/tests.rs` 增加测试（测试名含 `index`）：构造合法缓存后修改字段并重新计算校验和（可调用模块内 `fnv1a64` 或测试辅助函数），覆盖：魔数错误、版本错误、`level_count` 为 0 或超大（> 64）、`item_count` 超大/超出剩余字节、`node_size < 2`、各层节点数不满足 `ceil(prev/node_size)`、根层节点数不等于 1、节点/条目外包框包含 NaN/Inf、末尾存在多余字节；
- 每个分支断言 `read_hgisindex` 返回 `None`；并至少对一个篡改场景断言 `SpatialIndex::open_or_build` 会重建并写出可读缓存（`from_cache=false` 后再次调用为 `true`）；
- 不要改变现有解析逻辑，除非测试发现真实缺陷（如有请在 PR 说明修复）。

## 参考位置

- `crates/hgis-data/src/index/tests.rs`
- `crates/hgis-data/src/index/cache.rs`
- `crates/hgis-data/src/index/rtree.rs`

## 验收标准

- [ ] 覆盖上述全部边界分支，断言明确；
- [ ] `cargo test -p hgis-data index` 全部通过；
- [ ] 不新增依赖，不提交大文件。

## 验证命令

```bash
cargo test -p hgis-data index
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.7 [bench] data: 为 raster / table / index 增加 criterion 基准

**标签：** `help wanted` `area/data` `difficulty/medium`

## 背景

项目已有 `crates/hgis-core/benches/core_bench.rs` 和统一的 `cargo xtask bench` 汇总流程，但 `hgis-data` 还没有基准。请为 GeoTIFF 窗口读取与概览、属性表百万行分页/排序、R-tree 构建与查询补充可重复的基准，作为性能回归基线。

## 任务内容

- 新增 `crates/hgis-data/benches/data_bench.rs`（`[[bench]] name = "data_bench" harness = false`，criterion 已在 workspace 依赖中）；
- 基准用例建议：
-   - `table`: 构造 100 万行（复用/参考 `table::tests::performance_table` 的列式构造），测无排序分页与单列数值排序（首次 + 缓存命中）；
-   - `index`: 100 万网格条目 R-tree 批量构建、若干小窗口 bbox 查询（可参考 `index::tests`）；
-   - `raster`: 在小尺寸自生成 tiled TIFF 上重复读取窗口（可只测解码/拼装，或使用现有测试构造器公开出的辅助函数；避免巨量数据入库）；
- 确保每个 benchmark 的样本量/测量时间合理（`cargo bench` 可在数分钟内完成），并遵循现有 bench 风格；
- 可选：在 `docs/` 或 bench 文件头说明如何运行与解读结果。

## 参考位置

- `crates/hgis-core/benches/core_bench.rs`
- `crates/hgis-data/Cargo.toml`
- `crates/hgis-data/src/table/tests.rs`
- `crates/hgis-data/src/index/tests.rs`
- `crates/hgis-data/src/raster/tests.rs`
- `xtask/src/main.rs`

## 验收标准

- [ ] `cargo bench -p hgis-data --no-run` 与 `cargo bench -p hgis-data --bench data_bench` 可运行；
- [ ] `cargo bench --workspace --no-run` 通过（CI 的 bench-compile 步骤）；
- [ ] 不改变库代码行为；基准数据构造不依赖外部数据文件。

## 验证命令

```bash
cargo bench -p hgis-data --no-run
cargo bench -p hgis-data --bench data_bench -- --quick
cargo xtask bench
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.8 [render] canvas: 增加离屏清屏像素读回测试（wgpu offscreen texture）

**标签：** `good first issue` `area/render` `difficulty/medium`

## 背景

T0030 的画布清屏逻辑目前通过 Swift 侧的 CAMetalLayer 呈现与帧统计验证，但 Rust 侧缺少直接验证「清屏颜色真正写入 GPU 纹理」的测试。请增加离屏渲染测试，作为后续绘制管线（T0032+）的像素级回归基础。

## 任务内容

- 在 `crates/hgis-render/src/canvas.rs` 的 `#[cfg(test)] mod tests` 增加测试（测试名含 `canvas`）：
-   - 仅用 Metal 后端创建 `wgpu::Instance` → `request_adapter`（不绑定 surface）→ `request_device`；
-   - 创建 `Rgba8Unorm`（或 `Bgra8Unorm`）纹理，usage 含 `RENDER_ATTACHMENT | COPY_SRC`，尺寸如 4×4；
-   - 使用与 `render_frame` 相同的 `RenderPassDescriptor` + `LoadOp::Clear(color)` 执行清屏（可在 canvas.rs 抽出/复用一个小的清屏辅助函数以减少重复）；
-   - 拷贝到 `MAP_READ` 缓冲并异步映射读回，断言所有像素 RGBA 与设定清屏颜色一致（注意 sRGB 转换：若使用 sRGB 格式需按线性→sRGB 期望值比较，建议用 Rgba8Unorm 简化）；
-   - 测试在无 Metal 适配器的环境应优雅跳过或给出明确错误（如 `request_adapter` 失败时 `return` 或 `eprintln` 跳过，避免 CI 误报；本机 macOS 应实际执行）。

## 参考位置

- `crates/hgis-render/src/canvas.rs`
- `crates/hgis-render/Cargo.toml`

## 验收标准

- [ ] `cargo test -p hgis-render canvas` 通过；
- [ ] 测试真正执行 GPU 清屏并验证像素值，不是空断言；
- [ ] 不新增依赖；不改变 `CanvasRenderer` 公共 API（允许内部小重构）。

## 验证命令

```bash
cargo test -p hgis-render canvas
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.9 [swift] 设置页展示版本、许可与项目链接

**标签：** `good first issue` `area/swift` `difficulty/easy`

## 背景

应用设置窗口目前是占位内容（`SettingsPlaceholderView`）。请实现一个简洁的原生设置/关于信息页：展示 HGIS 版本、开源许可（PolyForm Noncommercial 1.0.0）、贡献与商业授权提示，以及指向仓库文档/赞助页的链接。

## 任务内容

- 更新 `apps/HGIS/Sources/HGISKit/AppShellView.swift` 中的 `SettingsPlaceholderView`（或新建 `SettingsView.swift` 并导出），展示：应用名与版本、许可摘要（非商业免费，商业用途需授权）、GitHub 仓库/贡献指南/商业授权/赞助说明链接；
- 使用 `Link` 打开 `https://github.com/chao-a-chao/HGIS` 及仓库内对应文档页面（URL 可集中为可测试的常量/结构体）；
- 保留简洁原生样式（`.form` / `GroupBox` 均可），窗口尺寸合理（约 460×300）；
- 在 `apps/HGIS/Tests/HGISTests/` 增加测试（Swift Testing）：验证版本信息与链接常量非空且指向正确仓库路径（可把可测试数据抽成 `SettingsInfo` 结构体）。

## 参考位置

- `apps/HGIS/Sources/HGISKit/AppShellView.swift`
- `apps/HGIS/Tests/HGISTests/AppShellTests.swift`
- `LICENSE`
- `COMMERCIAL-LICENSE.md`

## 验收标准

- [ ] `./apps/HGIS/scripts/build.sh debug` 构建通过；
- [ ] `./apps/HGIS/scripts/test.sh` 通过（含新增测试）；
- [ ] 不引入第三方 Swift 依赖；不改变商业授权/CLA 链接目标。

## 验证命令

```bash
./apps/HGIS/scripts/build.sh debug
./apps/HGIS/scripts/test.sh
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.10 [geom] 为测地/单位换算补充确定性属性测试

**标签：** `good first issue` `area/geom` `difficulty/easy`

## 背景

`hgis-geom` 已有测地与单位换算的参考测试，但缺少覆盖更广泛输入的确定性属性测试（不依赖随机种子/外部库）。请补充几何不变量测试，增强数值稳定性信心。

## 任务内容

- 在 `crates/hgis-geom/src/geodesic.rs`（或新增 tests）增加确定性伪随机（如 LCG/固定表）循环用例，覆盖：
-   - Vincenty/Geodesic 正反算往返一致性（不同纬度带、跨越本初子午线/国际日期变更线、高纬度、赤道）；
-   - 三角不等式（d(A,C) <= d(A,B) + d(B,C) + 容差）；
-   - 不同椭球（WGS84 与 CGCS2000）结果差异在合理范围；
- 在 `crates/hgis-geom/src/units.rs` 增加单位换算往返（角度弧度/度分秒、长度、面积）与非法输入测试；
- 测试应快速（毫秒级），不引入新依赖。

## 参考位置

- `crates/hgis-geom/src/geodesic.rs`
- `crates/hgis-geom/src/units.rs`
- `crates/hgis-geom/src/coord.rs`

## 验收标准

- [ ] `cargo test -p hgis-geom`（含 --no-default-features 轻量路径）通过；
- [ ] 新增测试名包含 `geodesic` / `units` 便于过滤；
- [ ] 容差选择合理并在注释中说明依据，不掩盖真实数值错误。

## 验证命令

```bash
cargo test -p hgis-geom
cargo test -p hgis-geom --no-default-features
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.11 [core] 为 MemoryBudget 增加并发预留学生测试/压力测试

**标签：** `good first issue` `area/core` `difficulty/easy`

## 背景

`hgis-core::budget::MemoryBudget` 使用原子操作做内存预算与许可（MemoryPermit）管理，现有测试以单线程为主。请补充多线程并发预留/释放测试，验证不会超限、RAII 释放后额度恢复、超限回调触发次数合理。

## 任务内容

- 在 `crates/hgis-core/src/budget.rs` 的 `#[cfg(test)]` 增加测试：
-   - 多线程（如 8 线程）并发 `try_reserve` 同一预算，成功预留总量永不超过 `limit`，全部 permit drop 后 `used() == 0`；
-   - 设置 `on_exceeded` 回调，验证超限时被调用且不会死锁/panic；
-   - 修改 `set_limit` 缩容/扩容后的剩余额度与并发行为合理；
-   - 测试使用 `std::thread` 与 `Arc`，不使用不稳定/随机依赖，运行时间 < 1s。

## 参考位置

- `crates/hgis-core/src/budget.rs`
- `crates/hgis-core/src/lib.rs`

## 验收标准

- [ ] `cargo test -p hgis-core budget` 通过；
- [ ] 测试多次运行稳定通过（无竞态导致的偶发失败）；
- [ ] 不修改公共 API（如发现竞态 bug 请先开 Issue 讨论）。

## 验证命令

```bash
cargo test -p hgis-core budget
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

### 4.12 [devx] 添加文档链接检查脚本 scripts/check_doc_links.sh

**标签：** `good first issue` `area/devx` `difficulty/easy`

## 背景

仓库文档数量较多（README + docs/01–14 + 根目录治理文档），相对链接与锚点可能因重构失效。请提供一个零依赖的检查脚本，帮助贡献者和 CI 快速发现坏链。

## 任务内容

- 新增 `scripts/check_doc_links.sh`（bash，仅用常见系统工具或内嵌 python3）：扫描 `README.md`、`docs/*.md` 与根目录 `*.md` 中的 Markdown 相对链接；
- 校验目标文件存在；对 `#anchor` 锚点可做基础校验或明确标注为提示（不阻塞）；忽略 `http(s)://`、`mailto:` 与代码块内示例链接；
- 发现坏链时打印文件:行号与目标并返回非零退出码，全部通过打印统计摘要返回 0；
- 在 `scripts/bootstrap.sh` 或文档中说明用法；如需接入 `cargo xtask ci`，请先与作者讨论（可先作为独立脚本提交）。

## 参考位置

- `README.md`
- `docs/`
- `scripts/bootstrap.sh`
- `.github/workflows/ci.yml`

## 验收标准

- [ ] `./scripts/check_doc_links.sh` 在当前仓库运行返回 0（若发现真实坏链请修复或在 PR 中列出）；
- [ ] 能正确报告故意引入的坏链（可临时测试，不提交）；
- [ ] 脚本可执行权限（`chmod +x`），POSIX/macOS 默认 bash 可用。

## 验证命令

```bash
./scripts/check_doc_links.sh
./scripts/bootstrap.sh
```

## 贡献流程提醒

- 请先在本 Issue 评论认领并简述思路（避免重复劳动）；
- PR 描述中请包含 `I have read and agree to the HGIS CLA v1.0`，每个提交使用 `git commit -s` 附带 `Signed-off-by`；
- PR 需经作者 [@chao-a-chao](https://github.com/chao-a-chao) 审核批准后合并（见 [GOVERNANCE.md](https://github.com/chao-a-chao/HGIS/blob/main/GOVERNANCE.md)）；
- 新人指引：[docs/15-新人贡献指南.md](https://github.com/chao-a-chao/HGIS/blob/main/docs/15-%E6%96%B0%E4%BA%BA%E8%B4%A1%E7%8C%AE%E6%8C%87%E5%8D%97.md)。

---

## 5. 维护者回复模板

**认领确认：**

```text
欢迎认领！思路可行，按文档里的验证命令完成即可。PR 记得带 CLA 声明与 Signed-off-by；有卡住的地方随时在本 Issue 回复。
```

**要求补充信息：**

```text
感谢 PR！目前还缺：
1. 对应测试（覆盖 xx 边界）；
2. `cargo xtask ci` 的通过记录；
3. docs/ 对应口径说明（如行为有变化）。
补充后我会重新审核。
```

**婉拒 / 超出范围：**

```text
感谢你的时间和贡献！这个改动超出了当前路线图范围（/与项目架构方向不一致），暂时不合并。欢迎看看 good first issue 清单里的其他任务，或先开 Issue 讨论设计。
```

**合并后致谢：**

```text
已合并，感谢贡献！已更新 CONTRIBUTORS.md；欢迎继续认领后续任务或参与 Review。
```
