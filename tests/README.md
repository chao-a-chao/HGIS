# 测试与基准数据目录

本目录存放跨 crate 共用的测试数据与说明。单个 crate 内部的单元测试数据仍放在各 crate 自己的 `tests/` 下。

## 目录结构

```
tests/
├── README.md              # 本说明
└── data/
    ├── golden/            # 黄金数据：小体积、确定性，随仓库提交
    ├── fixtures/          # 输入样例：小体积样例文件，随仓库提交
    └── generated/         # 运行时生成的大文件/中间结果（已 gitignore）
```

## 约定

- **golden/**：黄金结果用于回归对比（几何运算结果、坐标转换基准、渲染截图哈希等）。必须满足：
  - 体积小（单个文件建议 < 1 MiB，总量 < 50 MiB）；
  - 可复现（生成脚本与数据一起提交，记录来源与生成命令）；
  - 每个子目录放一个 `README.md` 或同目录 `*.meta.json` 说明数据来源、坐标系（EPSG）、软件版本。
- **fixtures/**：输入样例（如小范围 GeoJSON / GeoPackage / Shapefile / CSV），命名 `主题-说明.ext`，不要放真实敏感数据。
- **generated/**：测试运行时写出的文件，统一写到 `tests/data/generated/` 或系统临时目录，不提交。
- 所有数据必须遵守数据许可，引用第三方数据时在对应子目录说明出处与许可证。

## 快照测试（insta）

- 快照测试使用 `insta`，快照文件与测试同目录的 `snapshots/` 下（如 `crates/hgis-core/tests/snapshots/`）。
- 更新快照：`INSTA_UPDATE=always cargo test -p <crate>`；CI 中设置 `INSTA_UPDATE=no`（默认）确保快照不匹配时失败。
- 快照内容优先用 `assert_debug_snapshot!` / `assert_json_snapshot!`，避免包含时间戳、绝对路径等不稳定字段。

## 基准测试（criterion）

- 基准测试放在各 crate 的 `benches/` 目录，使用 `criterion`，`harness = false`。
- 模板见 `crates/hgis-core/benches/core_bench.rs`：分组 → 参数化 → 设置 `Throughput` → 断言黑盒结果。
- 运行单个基准：`cargo bench -p hgis-core --bench core_bench`。
- 运行全部基准并产出结果文件：`cargo xtask bench`，结果汇总写入 `target/bench-results/summary.json`。
- 只编译不运行：`cargo bench --workspace --no-run`（CI 门禁包含此步骤）。

## 测试运行器（nextest）

- 配置见 `.config/nextest.toml`，默认 profile 与 `ci` profile。
- 运行：`cargo nextest run --workspace`；CI 使用 `--profile ci`（输出 JUnit 到 `target/nextest/ci/junit.xml`）。
- 未安装 nextest 时 xtask 自动回退到 `cargo test --workspace`。
