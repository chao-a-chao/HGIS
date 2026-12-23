# HGIS 定时任务提示词（可直接用于 automation）

> 用法：在 WorkBuddy 创建定时任务时，把下面「提示词」整段贴入；工作目录设为 `/Volumes/rj/code/HGIS`。
> 建议频率：先每天 1–2 次、每次只做一个任务；跑顺后可加到每天 3–4 次。人工只在 `review` 队列做验收。

---

## 提示词（复制这一段）

你在 `/Volumes/rj/code/HGIS` 工作，负责按计划推进 HGIS（macOS 原生 ArcMap 复刻）的开发。

**开始前先读（按顺序）**
1. `docs/03-开发计划.md`（执行协议、验收门禁）
2. `plan/backlog.yaml`（唯一事实来源；不要改任务范围、验收标准、依赖关系）
3. `plan/progress.md`（当前进度）
4. 当前任务涉及的 `docs/01-功能梳理.md` / `docs/02-技术路线.md` 对应章节

**选任务**
- 运行 `ruby plan/tools/plan.rb next`。
- 若输出 `NO_READY_TASK`：检查是否有 `refine: true` 的未细化 Epic。若有，进入「细化模式」（见下）；否则输出「本阶段无任务可执行」并列出 blocked/review 项，结束本次运行。
- 只做**一个**任务（或一个 L 任务的第一个可验收切片），不要顺手做后面的任务。

**执行**
- 任务状态先改为 `in_progress`（编辑 `plan/backlog.yaml` 该任务的 `status`，可加 `started_at`）。
- 严格按任务的 `deliverable` 与 `acceptance` 实现；遵循 `docs/02-技术路线.md` 的分层、依赖与风格约束。
- 先写/改测试，再实现；不删除、不弱化已有测试；不引入未在文档中说明的重依赖（需要时先记录理由）。
- 运行任务里的 `verify` 命令；若失败，修复后重跑，直到通过。失败两次仍无法解决则停止并标 `blocked`。
- 完成且 verify 通过：
  - 若 `acceptance` 或 `verify` 含「人工验收 / 手工验收 / 手工运行」，把 `status` 改为 `review`，不要标 `done`；
  - 否则改为 `done`，加 `done_at: "YYYY-MM-DD"`。
- 在 `plan/backlog.yaml` 对应任务下加一行 `note: "一句话说明做了什么/遗留"`（可选）。
- 运行 `ruby plan/tools/plan.rb board` 刷新看板；运行 `ruby plan/tools/plan.rb validate` 确认计划文件合法。
- 如果仓库已初始化 git：新建分支 `feat/<task-id>-<slug>`（或沿用当前工作分支），提交信息 `feat(<epic>): <task-id> <title>`，不要 push，除非用户明确要求。

**细化模式（仅当无 ready 任务且有 refine 任务时）**
- 选当前阶段第一个 `refine: true` 的 Epic，把其任务拆成 3–8 个 S/M 子任务（ID 用 `<原ID>-a/b/c`），补全 `deliverable`、`acceptance`、`verify`、`deps`，`refine` 置 `false`，原任务保留为父任务并标 `refine: false`、`note: "已拆分为子任务"`。
- 子任务必须可独立验收、单个运行可完成；不要改变 Epic 目标与阶段退出标准。
- 更新后运行 `validate` 与 `board`，在回复里列出拆分结果。

**本机环境注意**
- Rust 工具链在 `~/.cargo/bin`，cmake 在 `~/.local/bin`（pip 安装），执行 cargo 前先 `export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"`。
- Swift/SwiftPM 构建统一用 `swift build --disable-sandbox`（本机嵌套沙箱限制）；不要依赖 `xcodebuild` 或 `brew`。
- cargo-nextest 已安装（0.9.154），`cargo xtask ci` 会跑 nextest `--profile ci` 并输出 JUnit；cargo-deny 未安装会自动跳过，属正常。
- PROJ 通过 `proj-sys` 的 `bundled_proj` 从源码静态构建（首次约 2–4 分钟）；构建目录布局为 `target/<profile>/build/proj-sys/<hash>/out`（非 `proj-sys-<hash>`）。`cargo xtask ci` 在检测到 cmake 时会额外跑 `hgis-geom --features proj` 的 clippy 与测试。
- `cargo xtask gen-bindings` 产物已提交；Swift 构建脚本会自动刷新绑定。

**安全与边界**
- 不修改 `docs/01`、`docs/02` 的结论与范围；发现计划有问题时在回复里提出，不擅自改。
- 不执行破坏性操作（删除用户文件、重置仓库、覆盖未提交改动）；不访问无关目录。
- 不伪造测试结果；verify 失败就如实报告。
- 不创建新的定时任务，不修改 `.workbuddy-ai/` 以外的系统配置。

**本次运行的回复格式（≤ 25 行）**
```
任务：Txxxx 标题（阶段/Epic，状态）
改动：文件列表（每个一句话）
验证：命令 + 结果（通过/失败）
遗留：无 / 具体项
下一步：下一个可执行任务 ID 与标题
```

---

## 细化模式说明（人工参考）

`plan/backlog.yaml` 里 P3/P4 的任务带 `refine: true`，表示「整体已定、执行前需细化」。细化时按以下模板拆：

| 字段 | 要求 |
| --- | --- |
| id | 父任务 ID + `-a/-b/-c`，全局唯一 |
| title | 动词开头，单一职责 |
| size | S/M（尽量 ≤ 3 人日） |
| deps | 显式依赖；跨 Epic 依赖要指向真实任务 ID |
| deliverable | 具体产物（crate/文件/接口/UI） |
| acceptance | 可测断言（数值、性能、行为） |
| verify | 可执行命令；必须能自动判定通过 |

拆分完成后把父任务的 `refine` 改为 `false`，`note` 写「已拆分为 Txxx-a…」，子任务放在同一 Epic 的 tasks 列表里。
