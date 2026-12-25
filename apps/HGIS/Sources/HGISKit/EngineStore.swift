import Foundation
import HGISFFI
import Observation

/// 引擎状态 Store（T0043）：单向数据流的 Swift 端投影。
///
/// 职责边界：
/// - 唯一事实来源是 Rust `Engine`（Session + 命令总线 + Undo 栈）；Store **不保存业务状态的第二份拷贝**，
///   只持有事件投影结果（`layers` / `selection` / `view` / `history`）并对外只读暴露；
/// - 所有变更必须经 `execute` / `executeWithConfirmation` / `undo` / `redo` 走命令总线，
///   Store 不提供绕过引擎直接改状态的写接口；
/// - 事件回调可能来自任意线程：非主线程的事件会切到 `MainActor`；`throttle`（默认 16ms）窗口内
///   到达的多批事件合并为一次投影，避免高频事件触发多次 SwiftUI 刷新。
@MainActor
@Observable
public final class EngineStore {
    /// 工程元数据投影。
    public private(set) var project: EngineProject
    /// 图层列表投影（顺序即绘制顺序，索引 0 在最下层）。
    public private(set) var layers: [EngineLayer]
    /// 选择状态投影（规范化）。
    public private(set) var selection: EngineSelection
    /// 视图状态投影。
    public private(set) var view: EngineView
    /// 历史栈摘要投影（Undo/Redo 按钮与菜单）。
    public private(set) var history: EngineHistory
    /// 最近一次操作失败的可读描述（成功后清空）。
    public private(set) var lastError: String?
    /// 已完成的事件投影批次数（诊断与测试观测节流合并用）。
    public private(set) var projectionPasses: Int = 0
    /// 已注册命令元数据（含 7 个内置命令）。
    public let commands: [EngineCommandInfo]

    @ObservationIgnored private let engine: Engine
    @ObservationIgnored private let throttle: Duration
    @ObservationIgnored private var forwarder: EventForwarder?
    @ObservationIgnored private var subscriptionId: UInt64?
    @ObservationIgnored private var pendingEvents: [EngineEventDto] = []
    @ObservationIgnored private var flushScheduled = false

    /// 由外部 `Engine` 构造 Store 并订阅事件。
    ///
    /// - Parameters:
    ///   - engine: 引擎桥接对象（Rust `Engine`）。
    ///   - throttle: 事件投影的合并窗口，默认 16ms（约一帧）；`.zero` 表示立即投影。
    public init(engine: Engine, throttle: Duration = .milliseconds(16)) throws {
        let initial: (
            commands: [EngineCommandInfo],
            project: EngineProject,
            layers: [EngineLayer],
            selection: EngineSelection,
            view: EngineView,
            history: EngineHistory
        )
        do {
            initial = (
                engine.commands().map(EngineCommandInfo.init),
                EngineProject(try engine.project()),
                try engine.layers().map(EngineLayer.init),
                EngineSelection(try engine.selection()),
                EngineView(try engine.view()),
                EngineHistory(try engine.history())
            )
        } catch let error as FfiError {
            throw EngineError(error)
        }
        self.engine = engine
        self.throttle = throttle
        self.commands = initial.commands
        self.project = initial.project
        self.layers = initial.layers
        self.selection = initial.selection
        self.view = initial.view
        self.history = initial.history
        let forwarder = EventForwarder { [weak self] events in
            if Thread.isMainThread {
                MainActor.assumeIsolated {
                    self?.enqueue(events)
                }
            } else {
                Task { @MainActor [weak self] in
                    self?.enqueue(events)
                }
            }
        }
        self.forwarder = forwarder
        self.subscriptionId = engine.subscribe(listener: forwarder)
    }

    /// 使用默认引擎（「未命名工程」+ 7 个内置命令）构造 Store。
    public convenience init(throttle: Duration = .milliseconds(16)) throws {
        try self.init(engine: Engine(), throttle: throttle)
    }

    /// 是否仍订阅着引擎事件。
    public var isSubscribed: Bool {
        subscriptionId != nil
    }

    /// 取消事件订阅（之后引擎事件不再驱动 Store）。
    public func unsubscribe() {
        guard let subscriptionId else { return }
        _ = engine.unsubscribe(subscriptionId: subscriptionId)
        self.subscriptionId = nil
    }

    /// 按 ID 查询命令元数据。
    public func commandInfo(_ commandId: String) -> EngineCommandInfo? {
        commands.first { $0.id == commandId }
    }

    /// 按 ID 查询图层投影。
    public func layer(id: UInt64) -> EngineLayer? {
        layers.first { $0.id == id }
    }

    // MARK: - 命令调用

    /// 同步执行命令（参数以 Swift 字典传入，内部编码为 JSON 对象）。
    ///
    /// 成功时返回结果并立即更新历史摘要；产生的事件经订阅回调进入投影队列。
    /// 失败时记录 `lastError` 并抛出可读的 `EngineError`（未知命令、参数错误、未确认等）。
    @discardableResult
    public func execute(
        _ commandId: String,
        params: [String: Any] = [:],
        confirm: Bool = false
    ) throws -> EngineCommandResult {
        let paramsJSON = try Self.encodeParams(params)
        do {
            let dto = try engine.execute(
                commandId: commandId,
                paramsJson: paramsJSON,
                confirm: confirm
            )
            let result = EngineCommandResult(dto)
            history = result.history
            lastError = nil
            return result
        } catch let error as FfiError {
            throw record(error)
        }
    }

    /// 异步执行命令（`async/await` 封装，供 async 调用点使用）。
    ///
    /// 内置命令在调用线程同步完成（很快）；长任务命令后续接入引擎异步命令总线。
    @discardableResult
    public func executeAsync(
        _ commandId: String,
        params: [String: Any] = [:],
        confirm: Bool = false
    ) async throws -> EngineCommandResult {
        try execute(commandId, params: params, confirm: confirm)
    }

    /// 带确认回调的命令执行：破坏性命令（`requiresConfirmation`）先异步询问用户，
    /// 回调返回 `false` 时抛出 `EngineError.confirmationDenied` 且**不执行**；无需确认的命令直接执行。
    @discardableResult
    public func executeWithConfirmation(
        _ commandId: String,
        params: [String: Any] = [:],
        confirm: @MainActor (EngineCommandInfo) async -> Bool
    ) async throws -> EngineCommandResult {
        if let info = commandInfo(commandId), info.requiresConfirmation {
            guard await confirm(info) else {
                throw EngineError.confirmationDenied(commandId: commandId)
            }
        }
        return try execute(commandId, params: params, confirm: true)
    }

    /// 撤销最近一条历史；无可撤销记录返回 `nil`。
    @discardableResult
    public func undo() throws -> EngineHistoryResult? {
        do {
            guard let dto = try engine.undo() else { return nil }
            let result = EngineHistoryResult(dto)
            history = result.history
            lastError = nil
            return result
        } catch let error as FfiError {
            throw record(error)
        }
    }

    /// 重做最近一次撤销；无可重做记录返回 `nil`。
    @discardableResult
    public func redo() throws -> EngineHistoryResult? {
        do {
            guard let dto = try engine.redo() else { return nil }
            let result = EngineHistoryResult(dto)
            history = result.history
            lastError = nil
            return result
        } catch let error as FfiError {
            throw record(error)
        }
    }

    /// 立即投影所有待处理事件（测试或需要同步刷新时可调用）。
    public func flushPendingEvents() {
        flush()
    }

    // MARK: - 事件投影

    /// 接收一批事件：按节流窗口合并后投影。
    private func enqueue(_ events: [EngineEventDto]) {
        guard !events.isEmpty else { return }
        pendingEvents.append(contentsOf: events)
        guard !flushScheduled else { return }
        flushScheduled = true
        if throttle == .zero {
            flush()
            return
        }
        let delay = throttle
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: delay)
            self?.flush()
        }
    }

    private func flush() {
        flushScheduled = false
        guard !pendingEvents.isEmpty else { return }
        let batch = pendingEvents
        pendingEvents.removeAll(keepingCapacity: true)
        for event in batch {
            apply(event)
        }
        projectionPasses += 1
        refreshHistory()
    }

    /// 事件 → Store 状态的映射（唯一的状态投影入口）。
    private func apply(_ event: EngineEventDto) {
        switch event {
        case .projectLoaded(let project, let layers, let view):
            self.project = EngineProject(project)
            self.layers = layers.map(EngineLayer.init)
            self.view = EngineView(view)
            selection = .empty
        case .layerAdded(let layer, let index):
            let item = EngineLayer(layer)
            if let existing = layers.firstIndex(where: { $0.id == item.id }) {
                layers[existing] = item
            } else {
                layers.insert(item, at: min(Int(index), layers.count))
            }
        case .layerRemoved(let layerId):
            layers.removeAll { $0.id == layerId }
            selection = selection.removingLayer(layerId)
        case .layerReordered(let layerId, let index):
            guard let from = layers.firstIndex(where: { $0.id == layerId }) else { return }
            let item = layers.remove(at: from)
            layers.insert(item, at: min(Int(index), layers.count))
        case .visibilityChanged(let layerId, let visible):
            guard let index = layers.firstIndex(where: { $0.id == layerId }) else { return }
            layers[index] = layers[index].withVisible(visible)
        case .selectionChanged(let activeLayer, let selected):
            var map: [UInt64: [UInt64]] = [:]
            for entry in selected {
                map[entry.layerId] = entry.featureIds
            }
            selection = EngineSelection(activeLayer: activeLayer, selected: map)
        case .viewChanged(let view):
            self.view = EngineView(view)
        case .projectCrsChanged(let crs):
            self.project = project.withCrs(crs)
        case .unknown:
            break
        }
    }

    /// 投影完成后同步历史摘要（撤销/重做/事件都可能改变历史栈）。
    private func refreshHistory() {
        do {
            history = EngineHistory(try engine.history())
        } catch let error as FfiError {
            lastError = EngineError(error).errorDescription
        } catch {
            lastError = error.localizedDescription
        }
    }

    // MARK: - 辅助

    private func record(_ error: FfiError) -> EngineError {
        let mapped = EngineError(error)
        lastError = mapped.errorDescription
        return mapped
    }

    /// 把 Swift 字典编码为 JSON 对象字符串（键排序保证结果稳定）。
    static func encodeParams(_ params: [String: Any]) throws -> String {
        if params.isEmpty {
            return "{}"
        }
        guard JSONSerialization.isValidJSONObject(params) else {
            throw EngineError.invalidInput("命令参数必须是可序列化的 JSON 对象")
        }
        do {
            let data = try JSONSerialization.data(withJSONObject: params, options: [.sortedKeys])
            guard let json = String(data: data, encoding: .utf8) else {
                throw EngineError.invalidInput("命令参数编码失败")
            }
            return json
        } catch let error as EngineError {
            throw error
        } catch {
            throw EngineError.invalidInput("命令参数编码失败：\(error.localizedDescription)")
        }
    }
}

/// FFI 回调转发器：把 Rust 事件回调转成闭包（`@unchecked Sendable` 因为回调本身不持有可变状态）。
private final class EventForwarder: EngineEventListener, @unchecked Sendable {
    private let onEvents: @Sendable ([EngineEventDto]) -> Void

    init(_ onEvents: @escaping @Sendable ([EngineEventDto]) -> Void) {
        self.onEvents = onEvents
    }

    func onEvents(events: [EngineEventDto]) {
        onEvents(events)
    }
}
