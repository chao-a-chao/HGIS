# ADR-0001 · 引擎 Command / 事件 / Undo 契约

- **状态**：已接受（Accepted）
- **日期**：2026-12-24
- **关联任务**：T0040（Session/Project 模型与事件，本 ADR 的落地）、T0041（命令注册表与命令总线）、T0042（Undo/Redo 事务框架）、T0043（Swift Bridge 与状态 Store）
- **关联文档**：`docs/17-可扩展架构与长期演进规划.md`（稳定端口：Command / EngineEvent / UndoStack）、`docs/20-引擎会话与事件口径.md`

---

## 背景

`hgis-engine` 在 T0040 之前只有骨架。桌面 GIS 的界面操作（打开数据、增删图层、改符号、查询、编辑）都作用在同一份工程状态上，
而 Swift 应用壳、命令面板、属性表、地图画布与未来的 Python/自动化脚本都需要读写这份状态。若不先固定契约，会出现：

- UI 各持一份状态副本，引擎改了 UI 不知道（状态漂移）；
- 操作不可重放、不可撤销，测试只能靠界面点击；
- 命令、Undo、FFI 三套机制各自定义"变更"，互相打架。

因此需要先冻结 **Command / 事件 / Undo 三者的职责边界与数据契约**，再在其上实现 T0041–T0043。

## 决策

### 1. Session 是唯一状态写者，事件是唯一变更载体

- `Session`（`hgis-engine::session`）持有 `Project`、`Vec<LayerEntry>`、`Selection`、`ViewState`、`next_layer_id`，是引擎状态的**唯一事实来源**；
- 任何状态变更都表达为一个 `EngineEvent`，由 `Session::apply` 校验并应用；变更方法（`add_layer`/`remove_layer`/`reorder_layer`/
  `set_visibility`/`set_selection`/`set_view`/`load_project`）只是「构造事件 + `apply`」的语法糖，**不绕过事件路径**；
- 事件应用实现只有一份（`apply_state`），因此「直接调用变更方法」与「重放事件序列」结果必然一致。

### 2. 事件携带「变更后」的增量值，且 `#[non_exhaustive]`

```rust
#[non_exhaustive]
pub enum EngineEvent {
    ProjectLoaded { project, layers, view },
    LayerAdded { layer, index },
    LayerRemoved { layer_id },
    LayerReordered { layer_id, index },
    VisibilityChanged { layer_id, visible },
    SelectionChanged { active_layer, selected },
    ViewChanged { view },
}
```

- 事件是**后状态**语义（`visible: bool` 为新值，而非「切换」），重放时无需读旧状态，顺序确定、幂等可验证；
- `#[non_exhaustive]`：后续新增事件类型不破坏下游（Swift / Python / 测试）的匹配，匹配方必须带通配分支；
- 事件与快照均可 `serde` 序列化（JSON），供 FFI（T0043）与持久化使用。

### 3. 快照是完整状态，与事件日志构成可重放日志

- `StateSnapshot { project, layers, selection, view, next_layer_id }` 可序列化；`next_layer_id` 一并入快照，保证重放后新分配的图层 ID 一致；
- `Session::snapshot()` 与 `Session::replay(&snapshot, &events)` 构成往返：同一快照 + 同一事件序列 → 同一状态（`Session` 本身 `PartialEq`）；
- 快照用于：工程保存/恢复、Undo 检查点（T0042）、测试断言、FFI 全量同步；
- 事件日志（`Session::events()`）用于：调试、增量同步、重放校验；**当前不设上限**（见「后果」）。

### 4. 先校验、后修改：失败不改变状态、不写日志

- 每个事件在修改前校验（图层存在性、ID 唯一、索引越界、名称非空、视图参数有限且 `scale > 0`、选择集引用的图层存在等）；
- 非法事件返回 `HgisError::InvalidInput`（仓库统一错误类型，不另设 `EngineError`），且**状态与事件日志保持不变**；
- 不做 `unwrap()/expect()` 于库路径（DoD 要求）。

### 5. 选择集规范化

- `Selection.selected` 按图层 ID 升序（`BTreeMap`）、要素 ID 升序去重、空列表不保留；
- 规范化在 `apply_state` 与 `from_snapshot` 中统一执行，快照与重放结果可直接 `==` 比较；
- 删除图层时同步清理其选择；若为活动图层则清空活动图层。

### 6. 命令（T0041）与 Undo（T0042）的定位

- **命令** = 「用户意图」：`CommandId` + 参数 schema + 执行函数。命令不直接改状态，而是**构造一个或多个 `EngineEvent`** 交给 `Session::apply`；
  长任务命令通过 `CancellationToken` 上报进度与取消（`hgis-core`），最终仍以事件表达状态变更；
- **Undo** = 「事件序列的可逆记录」：一次事务（命令）记录其产生的事件序列及逆操作/前置快照，Undo 应用逆序列（或恢复快照）并发出对应事件；
  Redo 重放原事件序列。由于事件是后状态且确定，**Undo/Redo 不需要第二套状态修改逻辑**；
- **Swift（T0043）** 只持有事件投影（`@Observable` Store），不复制业务状态；所有写操作经命令总线进入引擎。

### 7. 事件范围与节流

- `ViewChanged` 覆盖相机状态，因此重放能得到完整视图；但相机交互（拖动/缩放）会高频产生 `ViewChanged`：
  实现方应**按帧/去抖合并**后再写入事件日志（T0041/T0043 负责），会话层不做隐式去重；
- 选择集变更当前为**全量** `SelectionChanged { active_layer, selected }`：实现简单、重放安全，代价是大选择集事件体积大；
  后续可增加增量事件（如 `SelectionAdded/Removed`），在 `#[non_exhaustive]` 保护下向后兼容。

## 后果

**正面**

- 状态变更只有一条路径：易测试（12 项单测覆盖事件重放、快照一致、非法事件不变更状态）、易推理；
- 重放/快照为 Undo、持久化、FFI 全量同步提供统一基础，避免重复实现；
- 事件与快照可 JSON 序列化，Swift/Python 侧无需了解 Rust 内部结构；
- 错误语义统一为 `HgisError`，与其它 crate 一致。

**负面 / 需后续处理**

- 事件日志无上限（`Vec<EngineEvent>` 只增不减）：T0042 需要提供截断/压缩策略（按快照压缩历史），并在长会话中监控内存；
- `ViewChanged` 与全量 `SelectionChanged` 在高频/大选择集下体积偏大：需要去抖与增量事件（已列为后续项）；
- 快照是全量拷贝（`layers.clone()` 等）：大图层集合时 `snapshot()` 成本线性增长，Undo 应优先使用逆操作/增量而非每步快照；
- `Session` 目前单线程写（`&mut self`）：T0041 需要确定写线程模型（单写者 + 消息队列），并保证 FFI 侧调用序列化。

## 未决问题（后续 ADR / 任务跟进）

1. 事件日志的截断与持久化格式（是否带版本号、是否落盘）——T0042/T0043 期间决定；
2. 命令参数 schema 的具体形态（JSON Schema vs 自描述 Rust 类型）——T0041；
3. 增量选择事件与 `ViewChanged` 去抖参数——T0041/T0043；
4. 多文档（多窗口）与会话的关系：一个窗口一个 `Session` 还是一个进程一个 `Session`——T0050 之后评估。
