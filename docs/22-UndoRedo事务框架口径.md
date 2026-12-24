# 22 · Undo/Redo 事务框架口径（T0042）

> 任务：T0042「Undo/Redo 事务框架」（M，依赖 T0041，Issue [#18](https://github.com/chao-a-chao/HGIS/issues/18)）。
> 交付：事务边界（`begin/commit/rollback`，支持嵌套）、逆操作（逆事件）、Undo/Redo 双栈、容量与内存上限、事务合并、事件通知。
> 验收：嵌套事务回滚正确；撤销后状态快照与执行前一致；Redo 在新操作后清空；超上限淘汰最旧；合并规则可测；Undo/Redo 产生事件。
> 验证：`cargo test -p hgis-engine undo`；`cargo xtask ci`。

## 1. 模块与公开 API（`hgis_engine::undo`）

| 文件 | 职责 |
| --- | --- |
| `crates/hgis-engine/src/undo.rs` | 事务栈、逆事件推导、历史栈、上限淘汰、合并、内存估算 |
| `crates/hgis-engine/src/undo/tests.rs` | 16 项测试：限制校验、单步/多步撤销重做、嵌套、全部事件类型逆操作、合并、淘汰、总线集成 |

| 类型 / 函数 | 说明 |
| --- | --- |
| `HistoryLimits { max_entries, max_bytes }` | 上限配置；默认 `DEFAULT_MAX_ENTRIES = 100` 条、`DEFAULT_MAX_BYTES = 16 MiB`（估算字节）；`new` 仅构造，`with_limits`/`set_limits` 校验 ≥ 1 |
| `HistoryAction` | `Commit` / `Undo` / `Redo` / `Rollback`；`as_str()` 返回稳定短名 |
| `HistoryOutcome` | `action`、`label`、`events`（本次实际应用到会话的事件）、`merged`（仅 `Commit` 可能为 `true`） |
| `HistorySummary` | 历史摘要（`label/merge_key/event_count/bytes`，可 serde 序列化，供菜单） |
| `UndoStack` | `new()`、`with_limits`、`limits`、`set_limits`、`begin`、`begin_mergeable`、`commit`、`rollback`、`undo`、`redo`、`can_undo/can_redo`、`undo_label/redo_label`、`undo_depth/redo_depth`、`history_bytes/redo_bytes`、`evicted_count`、`is_in_transaction`、`open_depth`、`undo_entries/redo_entries`、`clear` |
| `CommandBus::execute_in_transaction(session, history, command, params, options)` | 在事务中执行同步命令：`begin`（标签 = 命令 `title`）→ 执行 → 成功 `commit`，失败 `rollback`；校验失败/未知命令不开启事务 |
| `CommandBus::undo(session, history)` / `redo(session, history)` | 调用历史栈撤销/重做，并把实际应用的事件**发布给订阅者**；无记录返回 `Ok(None)` |

## 2. 事务模型

- **开启**：`begin(&session, label)` / `begin_mergeable(&session, label, merge_key)` 记录当前 `StateSnapshot` 与会话事件日志位置；
  空标签回退为 `"未命名操作"`；空合并键（含纯空白）返回 `InvalidInput`；
- **提交**：`commit(&mut session)` 收集事务期间产生的净事件：
  - **最外层**：校验「从 `before` 模拟应用净事件后的快照 == 当前会话快照」，再计算逆事件、生成一条历史记录（或合并），清空 Redo；空事务不产生记录并返回 `Ok(None)`；
  - **嵌套**：净事件并入父事务，返回 `Ok(None)`，不产生历史记录；
- **回滚**：`rollback(&mut session)` 应用逆事件恢复到事务开始前（嵌套时外层保持打开），返回应用的逆事件；
  外层回滚会丢弃已提交的内层修改；无进行中的事务时 `commit/rollback` 返回 `InvalidInput("没有进行中的事务…")`；
- **事件日志**：会话事件日志保持追加语义——提交追加命令事件，回滚/撤销/重做追加对应逆事件/原事件；
  嵌套内层回滚的事件与逆事件留在日志（审计/重放一致），但**不计入外层事务的净事件**（因此撤销外层不会重新带回内层已回滚的修改）；
- **失败保护**：撤销/重做/回滚过程中任一步失败，会话恢复为操作前的副本，历史栈条目复位，返回错误。

## 3. 逆事件推导（`invert_event`）

对事务中每个 `EngineEvent`，以「应用该事件前的会话状态」推导逆事件；逆事件列表按逆序应用即撤销。

| 正向事件 | 逆事件 |
| --- | --- |
| `ProjectLoaded { .. }` | `ProjectLoaded { project: 旧工程, layers: 旧图层, view: 旧视图 }` |
| `LayerAdded { layer, .. }` | `LayerRemoved { layer_id: layer.id }` |
| `LayerRemoved { layer_id }` | `LayerAdded { layer: 旧条目, index: 旧索引 }`（恢复条目、顺序与选择清理前的状态） |
| `LayerReordered { layer_id, .. }` | `LayerReordered { layer_id, index: 旧索引 }` |
| `VisibilityChanged { layer_id, .. }` | `VisibilityChanged { layer_id, visible: 旧值 }` |
| `SelectionChanged { .. }` | `SelectionChanged { active_layer: 旧活动图层, selected: 旧选择集 }` |
| `ViewChanged { .. }` | `ViewChanged { view: 旧视图 }` |

- `EngineEvent` 为同 crate 的 `#[non_exhaustive]` 枚举，`invert_event` 做**穷尽匹配**：未来新增事件类型时编译器会强制补齐逆操作；
- 撤销/重做/回滚后与目标快照做精确比较；若不一致（典型场景：`ProjectLoaded` 逆事件会把 `next_layer_id` 重算为 `max_id + 1`，
  而事务前快照可能因删除过最高 ID 图层而存在「空洞」），调用 `Session::restore_snapshot` 以目标快照**精确恢复状态并保留事件日志**；
  测试 `undo_restores_next_layer_id_exactly_after_project_loaded` 覆盖该边界。

## 4. 历史栈、上限与淘汰

- **双栈**：`Undo` 栈与 `Redo` 栈；新提交清空 Redo（标准语义）；撤销把条目从 Undo 移到 Redo，重做反之；
- **条目内容**：`label`、`merge_key`、`before` 快照、`after` 快照（仅撤销时记录，用于重做校验，重做后清空）、正向事件、逆事件、估算字节数；
- **估算字节数**：`size_of` 结构体 + 字符串长度 + 选择集/事件载荷（近似值，不含分配器开销），提交/合并时计算并累计；
- **淘汰策略**：超过 `max_entries` 或 `max_bytes` 时从 Undo 栈**最旧**开始淘汰，`evicted_count` 累加；
  **至少保留最新一条**（即使单条超过 `max_bytes`），保证刚执行的操作仍可撤销；
- **`set_limits`**：校验新上限（非法则保持原配置并返回错误），合法则立即按新上限淘汰最旧记录；
- **`clear`**：清空 Undo/Redo 与字节计数（不影响进行中的事务）；
- **预算范围**：上限约束 Undo 栈；Redo 栈随撤销从 Undo 弹出，深度不超过 Undo 曾达到的深度，新提交即清空。

## 5. 合并规则

- 仅当**同时满足**以下条件时，新提交并入 Undo 栈顶记录：
  1. 新事务以 `begin_mergeable` 开启且 `merge_key` 非空；
  2. 栈顶记录的 `merge_key` 与之相同；
  3. **Redo 栈为空**（撤销后的新操作另起分支，不与旧记录合并）；
- 合并结果：`before` 取栈顶记录（最早）的 `before`，正向事件拼接（旧 + 新），逆事件从 `before` 重新推导，`after` 清空，标签取最新一次；
- `HistoryOutcome::events` 只包含本次提交新增的正向事件（`merged = true` 表示已并入上一条）；
- 普通 `begin`（无合并键）、不同 `merge_key`、撤销后的提交均不合并，各占一条历史。

## 6. 事件通知与命令总线集成

- `rollback` / `undo` / `redo` 返回的 `HistoryOutcome::events` 即实际应用到会话的事件（逆事件或原事件）；
- `CommandBus::undo` / `CommandBus::redo` 在历史栈操作成功后把事件按顺序发布给订阅者，Swift 侧（T0043）据此同步 UI；
- `CommandBus::execute_in_transaction`：事务标签取命令 `title`；命令成功则提交（事件由命令执行路径发布一次），
  命令失败（未知命令、未确认、参数错误、处理器错误/panic、取消）时命令自身已回滚且事务被弹出，不留历史、不发布中间事件；
- 事务内执行多条命令时可直接使用 `UndoStack::begin` + `CommandBus::execute` + `UndoStack::commit`；
- 异步命令（`execute_async`）应先 `finish` 写回会话，再 `commit` 事务。

## 7. 测试（16 项，`cargo test -p hgis-engine undo`）

| 测试 | 覆盖点 |
| --- | --- |
| `history_limits_defaults_and_validation` | 默认上限（100 条 / 16 MiB）、初始状态、`with_limits`/`set_limits` 非法值拒绝且不生效 |
| `single_undo_and_redo_restore_exact_snapshot` | 单条历史提交/撤销/重做；撤销后快照 == 事务前、重做后快照 == 撤销前；字节计数、标签、摘要、重复撤销/重做返回 `None` |
| `multiple_transactions_undo_and_redo_in_lifo_order` | 3 条历史按 LIFO 逐条撤销到初始、再逐条重做到最终，快照逐步一致 |
| `redo_is_cleared_by_new_commit` | 撤销两次后新提交清空 Redo，只能撤销新操作 |
| `nested_transactions_commit_and_rollback` | 内层回滚（发出逆事件、外层仍打开、状态仅保留外层修改）、外层继续操作并提交、撤销/重做不含已回滚修改 |
| `nested_commit_folds_into_outer_single_entry` | 内层提交返回 `None`、并入外层为一条历史，一次撤销同时撤销两层 |
| `outer_rollback_discards_committed_inner` | 外层回滚丢弃已提交内层修改，回到初始快照且无历史 |
| `commit_and_rollback_edge_cases` | 无事务时 `commit/rollback` 报错；空事务不产生记录；空标签回退默认名；空合并键拒绝且不开启事务 |
| `inverse_covers_all_event_kinds_and_round_trips` | 7 种事件（`ProjectLoaded/LayerAdded/LayerRemoved/LayerReordered/VisibilityChanged/SelectionChanged/ViewChanged`）逐个逆操作，全部撤销回到初始、全部重做回到最终 |
| `undo_restores_next_layer_id_exactly_after_project_loaded` | `next_layer_id` 存在空洞时 `ProjectLoaded` 撤销以快照精确恢复（next=3），重做恢复载入后状态 |
| `merge_consecutive_same_key_transactions` | 相同 `merge_key` 连续提交合并为一条（`event_count=2`），一次撤销回退两步、重做恢复最终视图 |
| `merge_requires_same_key_and_empty_redo` | 不同 `merge_key` 不合并、无合并键不合并、Redo 非空时相同键也不合并（另起分支），新提交清空 Redo |
| `evicts_oldest_when_over_entry_limit` | `max_entries=2` 提交 3 条淘汰最旧；两次撤销只能回到「添加 A」之后，无法回到初始 |
| `byte_limit_evicts_oldest_and_keeps_newest` | `max_bytes=1` 时每条提交淘汰旧记录且保留最新一条（超限仍可撤销/重做）；`set_limits` 收紧到容纳不下两条时淘汰最旧 |
| `set_limits_truncates_history` | 收紧条数上限立即淘汰 2 条、`clear` 清空双栈与字节计数 |
| `bus_execute_in_transaction_undo_redo_publish_events` | 总线事务执行（标签 = 命令标题）、`bus.undo/redo` 发布逆事件/原事件给订阅者、参数错误/未确认/未知命令不留事务与历史且不发布事件、无历史返回 `None` |

## 8. 已知边界与后续

1. **历史仅存内存**：未持久化，进程退出即丢失；后续工程格式（T1001）可选择性保存检查点。
2. **逆事件覆盖由编译器强制**：同 crate 新增 `EngineEvent` 变体必须同步补齐 `invert_event`（否则编译失败），这是有意的约束。
3. **`ProjectLoaded` 的 `next_layer_id` 空洞**：逆事件重算会丢失空洞，依赖 `restore_snapshot` 兜底精确恢复；事件序列本身仍用于 UI 通知。
4. **内存估算为近似值**：`size_of` + 载荷长度，不含分配器开销与 `BTreeMap` 节点真实大小；上限按估算值执行。
5. **上限只约束 Undo 栈**：Redo 栈不计入 `max_bytes`，但深度受 Undo 历史限制且新提交即清空。
6. **合并无时间窗口**：只按 `merge_key` 判定，调用方（如 Swift 手势结束）负责在合适的时机切换合并键或使用普通事务。
7. **外部直接改状态的风险**：历史栈假设会话变更都经由事务/命令总线；若在历史之外直接修改会话，撤销以事务前快照为准恢复（可能覆盖外部修改）。
   调用方应保持单写者并让所有变更经过总线。
8. **`execute_in_transaction` 仅支持同步命令**：异步长任务需 `finish` 后再提交事务；事务内多条命令用 `begin/execute/commit` 手工组合。
9. **撤销/重做仍向会话事件日志追加事件**：日志只增不减（与 T0040/T0041 一致），后续按快照压缩或截断。
10. **未接入 FFI/Swift**：`HistorySummary` 已可序列化，T0043 将暴露 `can_undo/undo_label/undo/redo` 给状态 Store。

## 9. 验证记录

- `cargo test -p hgis-engine undo`：16 项全部通过；
- `cargo test -p hgis-engine`：46 项（session 12 + command 18 + undo 16）全部通过；
- `cargo clippy --workspace --all-targets -- -D warnings`：零警告；
- `cargo xtask ci`：fmt / clippy / nextest / bench-compile / layering 全绿。
