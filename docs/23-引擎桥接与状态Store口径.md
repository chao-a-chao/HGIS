# 23 · 引擎桥接与状态 Store 口径（T0043）

> 任务：T0043「Swift Bridge 与状态 Store」（M，依赖 T0004、T0041）。
> 交付：`hgis-ffi` 引擎桥接、Swift 类型封装、`@Observable` 状态 Store、事件投影、命令调用辅助。
> 验收：图层增删事件能驱动 Store 更新；无重复状态；`MainActor` 隔离正确；命令失败返回可读错误；`./apps/HGIS/scripts/test.sh` 与 `cargo xtask ci` 通过。
> 验证：`./apps/HGIS/scripts/test.sh`（等价 `xcodebuild test`）、`cargo test -p hgis-ffi`、`cargo xtask ci`。

## 1. 模块与公开 API

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-ffi/src/engine.rs` | 引擎桥接：`Engine` 对象、`EngineEventListener` 回调接口、DTO 镜像与转换（只转发，不含业务逻辑） |
| `crates/hgis-ffi/src/engine/tests.rs` | 8 项 Rust 测试（默认状态、命令/事件、确认与回滚、参数错误、撤销重做、选择/视图、取消订阅） |
| `apps/HGIS/Sources/HGISKit/EngineTypes.swift` | Swift 侧类型封装：`EngineError` 与 `EngineProject/Layer/Selection/View/History/CommandInfo/CommandResult/HistoryResult` |
| `apps/HGIS/Sources/HGISKit/EngineStore.swift` | `@MainActor @Observable EngineStore`（事件投影 + 节流合并 + 命令调用辅助）与 `EventForwarder` |
| `apps/HGIS/Tests/HGISTests/EngineStoreTests.swift` | 8 项 Swift 测试（投影、确认、撤销重做、错误、节流、取消订阅、选择规范化） |
| `apps/HGIS/Sources/HGISFFI/hgis_ffi.swift`、`Sources/hgis_ffiFFI/include/hgis_ffiFFI.h` | `cargo xtask gen-bindings` 重新生成的绑定（已提交） |

### 1.1 Rust FFI（`hgis_ffi::engine`）

| 类型 / 方法 | 说明 |
| --- | --- |
| `Engine::new() -> Result<Arc<Engine>, FfiError>` | 默认引擎：「未命名工程」+ 6 个内置命令 + 空历史栈 |
| `Engine::project() / layers() / selection() / view() / history()` | 只读状态镜像（`ProjectDto` / `Vec<LayerDto>` / `SelectionDto` / `ViewDto` / `HistoryDto`） |
| `Engine::commands() -> Vec<CommandInfoDto>` | 已注册命令元数据（id/title/description/category/icon/requires_confirmation/undoable） |
| `Engine::execute(command_id, params_json, confirm) -> Result<CommandResultDto, FfiError>` | 在事务中执行命令：成功入历史栈并按事件增量返回；失败回滚且不推送事件 |
| `Engine::undo() / redo() -> Result<Option<HistoryResultDto>, FfiError>` | 撤销/重做；`None` 表示无记录；成功推送逆事件/原事件 |
| `Engine::subscribe(listener) -> u64` / `unsubscribe(id) -> bool` / `listener_count() -> u32` | 事件订阅管理 |
| `EngineEventListener::on_events(events: Vec<EngineEventDto>)` | `#[uniffi::export(foreign)]` 回调接口（Swift 实现；`Send + Sync`） |
| `EngineEventDto` | 7 种引擎事件镜像 + `Unknown { debug }`（`EngineEvent` 为 `#[non_exhaustive]`，新增事件不会破坏兼容） |

`Engine` 内部结构：`Mutex<EngineInner { session, history }>` + 不可变 `CommandBus` + 监听器表；
所有变更都走 `CommandBus::execute_in_transaction` / `CommandBus::undo` / `CommandBus::redo`，
**事件在释放会话锁之后**才回调监听器——回调期间桥接层不持有任何内部锁，Swift 可在回调里安全调用只读方法，
不会出现回调重入死锁。

参数 JSON 口径：空串视为空对象 `{}`；必须是 JSON 对象（数组/标量报「参数必须是 JSON 对象」）；
非法 JSON 报「参数不是合法 JSON：…」。

### 1.2 事件 DTO 映射

| `EngineEvent` | `EngineEventDto` | 投影到 Store |
| --- | --- | --- |
| `ProjectLoaded { project, layers, view }` | 同名 | 替换 `project` / `layers` / `view`，清空 `selection` |
| `LayerAdded { layer, index }` | 同名（`index: u64`） | 按 `index` 插入（同 ID 则替换） |
| `LayerRemoved { layer_id }` | 同名 | 移除图层，并清理该层选择/活动图层 |
| `LayerReordered { layer_id, index }` | 同名 | 移除后按 `index` 插入 |
| `VisibilityChanged { layer_id, visible }` | 同名 | 原地更新 `visible` |
| `SelectionChanged { active_layer, selected }` | `selected` 展开为 `Vec<LayerSelectionDto>`（按图层 ID 升序） | 规范化（排序去重、丢空列表）后替换 `selection` |
| `ViewChanged { view }` | 同名 | 替换 `view` |
| 其他（未来新增） | `Unknown { debug }` | 忽略（不破坏旧客户端） |

两处语义细节（与引擎状态保持一致）：
1. `SelectionChanged` 事件记录的是**原始入参**（引擎按约定在状态里规范化）；Store 在投影时做同样的规范化（`EngineSelection.init` 排序去重、空列表不保留）。
2. `LayerRemoved` 只发一个事件，选择集/活动图层的清理是引擎在状态里**静默完成**的；Store 在 `.layerRemoved` 分支同步调用 `removingLayer` 保持投影一致。

### 1.3 错误映射

`HgisError` → `FfiError`（`InvalidInput / Unsupported / Cancelled / Internal`）→ Swift `EngineError`
（`invalidInput / unsupported / cancelled / internalError / confirmationDenied`），保留引擎中文信息；
`EngineError.errorDescription` 可直接用于 UI 提示。未知命令、参数校验失败、图层不存在、未确认的破坏性命令都是 `invalidInput`。

## 2. 单向数据流

```
SwiftUI / 调用方
   │  execute / executeAsync / executeWithConfirmation / undo / redo
   ▼
EngineStore（@MainActor @Observable，只读投影）
   │  Engine FFI（只转发）
   ▼
CommandBus.execute_in_transaction ──► Session.apply ──► UndoStack
   │  （释放会话锁后）publish_events
   ▼
EngineEventListener.onEvents（Swift EventForwarder）
   │  主线程：MainActor.assumeIsolated 同步入队；非主线程：Task { @MainActor }
   ▼
EngineStore.enqueue ──(throttle 窗口合并)──► flush ──► apply(event) 投影 ──► SwiftUI 刷新
```

- Store 不提供绕过命令总线的写接口：投影属性全部 `public private(set)`，`commands` 为 `let`；
- 唯一写入路径是 `execute` / `executeWithConfirmation` / `undo` / `redo`（以及引擎事件回调）；
- 业务数据（要素、几何、属性）不在 Swift 侧复制，Store 只保存 UI 需要的投影（图层条目、选择、视图、历史摘要）。

## 3. 状态 Store 口径（`HGISKit.EngineStore`）

| 成员 | 说明 |
| --- | --- |
| `project / layers / selection / view / history` | 只读投影（`EngineProject/Layer/Selection/View/History`） |
| `commands: [EngineCommandInfo]` | 初始化时读取的已注册命令元数据 |
| `lastError: String?` | 最近一次失败的可读描述；成功后清空 |
| `projectionPasses: Int` | 已完成的事件投影批次数（诊断/测试观测节流合并） |
| `init(engine:throttle:) throws` / `init(throttle:) throws` | 读取初始快照并 `subscribe`；`throttle` 默认 16ms，`.zero` 立即投影 |
| `execute(_:params:confirm:) throws -> EngineCommandResult` | 同步执行：参数 `[String: Any]` 经 `JSONSerialization`（`.sortedKeys`）编码为 JSON 对象 |
| `executeAsync(_:params:confirm:) async throws -> EngineCommandResult` | `async/await` 封装（内置命令同步完成；长任务后续接引擎异步命令） |
| `executeWithConfirmation(_:params:confirm:) async throws` | `requiresConfirmation` 命令先 `await confirm(info)`；返回 `false` 抛 `confirmationDenied` 且不执行；非破坏性命令不询问 |
| `undo() / redo() throws -> EngineHistoryResult?` | 无可撤销/重做记录返回 `nil` |
| `flushPendingEvents()` | 立即投影待处理事件 |
| `unsubscribe()` / `isSubscribed` | 取消/查询事件订阅 |
| `commandInfo(_:)` / `layer(id:)` | 按 ID 查询命令元数据 / 图层投影 |

**线程模型**：Store 为 `@MainActor`；Rust 事件回调线程 = 触发操作的线程。`EventForwarder` 判断
`Thread.isMainThread`：主线程回调走 `MainActor.assumeIsolated` 同步入队（同步 `execute` 返回时投影已完成，
测试确定）；后台线程回调走 `Task { @MainActor }` 切主线程。`EventForwarder` 用 `@unchecked Sendable`
（只持有一个 `@Sendable` 闭包，无可变状态），闭包对 Store 弱引用，避免循环引用。

**节流合并**：`enqueue` 把事件追加到 `pendingEvents`；窗口内已有待处理任务则只追加；首个事件调度
`Task.sleep(throttle)` 后 `flush`：按序 `apply` 全部事件 → `projectionPasses += 1` → `refreshHistory()` 与引擎对齐。
`throttle == .zero` 时同步 `flush`。测试覆盖：40ms 窗口内 3 条 `layer.add` 命令合并为 1 次投影。

**历史摘要**：`execute/undo/redo` 用返回值里的 `history` 立即更新（即使事件仍在节流队列里，按钮状态也即时正确）；
每次投影结束再 `refreshHistory()` 与引擎对齐。

## 4. 测试

Rust（`cargo test -p hgis-ffi`，8 项 `engine::tests::*`）：

| 测试 | 覆盖 |
| --- | --- |
| `default_engine_state_and_commands` | 默认工程/空状态/6 个内置命令/`layer.remove` 需确认 |
| `execute_add_layer_publishes_event_and_updates_state` | 事件、返回值 `layer_id`、历史摘要、监听器收到同批次事件、取消订阅 |
| `layer_remove_requires_confirmation_and_keeps_state` | 未确认拒绝且状态/历史/事件均不变；确认后删除并入历史 |
| `remove_layer_cleans_projected_selection` | 删除活动图层后选择与活动图层清空 |
| `parameter_and_command_errors_are_readable` | 未知命令、缺参、非法 JSON、非对象、图层不存在、非法缩放、空参数串 |
| `undo_redo_publish_inverse_and_original_events` | 逆事件/原事件推送、历史摘要、无记录返回 `None` |
| `selection_and_view_events_round_trip` | 选择事件保留原始入参而状态规范化；视图事件字段 |
| `unsubscribe_stops_delivery` | 取消订阅、重复取消、未知 ID、监听器计数 |

Swift（`./apps/HGIS/scripts/test.sh`，8 项 `EngineStoreTests`）：

| 测试 | 覆盖 |
| --- | --- |
| `defaultStoreProjectsEngineState` | 初始投影、命令元数据、订阅状态 |
| `layerEventsDriveStoreProjection` | 增删/可见性/顺序/选择事件逐步驱动投影；删除活动图层清理选择；每命令一次投影 |
| `destructiveCommandRequiresConfirmation` | 未确认报错且不改状态；确认回调拒绝抛 `confirmationDenied`；同意后执行；非破坏性命令不询问 |
| `undoRedoRestoreProjection` | 撤销/重做还原图层与历史摘要；无记录返回 `nil` |
| `asyncExecuteAndReadableErrors` | `executeAsync`、未知命令、图层不存在、不可序列化参数、`lastError` 清空 |
| `throttleCoalescesEvents` | 节流窗口内 3 批事件合并为 1 次投影；手动刷新立即投影 |
| `unsubscribeStopsProjection` | 取消订阅后事件不再驱动 Store，历史摘要仍更新 |
| `selectionNormalization` | 选择规范化（排序去重/丢空列表）与 `removingLayer` |

验证输出摘要：`cargo test -p hgis-ffi` 14 项全过；`./apps/HGIS/scripts/test.sh` 24 项（4 个套件）全过；
`cargo xtask ci` 全绿（fmt / clippy `-D warnings` / nextest / bench-compile / geom-min / layering 12 crates 43 deps OK）。

## 5. 已知边界与后续

1. **未接入界面布局**：`AppShellView` 仍为占位侧栏/状态栏；Store 已可在 SwiftUI 中直接 `@State` 使用，窗口/侧栏接入留给 T0050（主窗口与停靠系统）。
2. **长任务异步命令未暴露**：`CommandBus::execute_async` / `AsyncCommand`（进度、取消）尚未经 FFI 暴露；`executeAsync` 目前只是 `async` 封装，内置命令同步完成。
3. **参数 schema 未结构化暴露**：`CommandInfoDto` 只含元数据（不含 `ParamSchema`），Swift 侧按命令约定传 JSON 字典；后续可在 `CommandInfoDto` 增加参数字段描述供命令面板生成表单。
4. **未暴露工程载入/快照**：`ProjectLoaded` 事件已在 DTO 中，但 FFI 没有 `load_project` / `from_snapshot` 入口（T1001 `.hgisproj` 工程格式接入时补）；`Engine::new` 固定「未命名工程」。
5. **视图事件未去抖**：`ViewChanged` 依赖 Store 的 16ms 节流合并；相机高频交互的节流策略由 T0050/T0034 处理。
6. **回调线程约定**：同步命令的监听器回调发生在调用线程（Store 的 `execute` 在主线程，因此是同步投影）；未来若从后台线程调用 `Engine`，Store 会自动切主线程，但事件到达顺序仍需调用方保证不并发执行命令。
7. **`Engine` 单写者**：`Mutex<Session + UndoStack>` 串行化所有写操作；并发调用会排队（非阻塞场景可接受）。
