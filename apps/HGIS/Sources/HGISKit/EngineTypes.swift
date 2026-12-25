import Foundation
import HGISFFI

/// 引擎错误：把 FFI 错误（`FfiError`）与 Swift 侧前置校验失败映射为可读的 Swift 错误。
public enum EngineError: Error, LocalizedError, Equatable, Sendable {
    /// 参数/状态不合法（含未知命令、参数校验失败、未确认的破坏性命令）。
    case invalidInput(String)
    /// 暂不支持的操作。
    case unsupported(String)
    /// 操作被取消。
    case cancelled
    /// 内部错误（锁损坏、panic 等）。
    case internalError(String)
    /// 破坏性命令未获确认（`executeWithConfirmation` 的确认回调返回 false）。
    case confirmationDenied(commandId: String)

    /// 由 FFI 错误映射（保留引擎给出的中文错误信息）。
    public init(_ error: FfiError) {
        switch error {
        case .InvalidInput(let message): self = .invalidInput(message)
        case .Unsupported(let message): self = .unsupported(message)
        case .Cancelled: self = .cancelled
        case .Internal(let message): self = .internalError(message)
        }
    }

    public var errorDescription: String? {
        switch self {
        case .invalidInput(let message): "无效输入：\(message)"
        case .unsupported(let message): "不支持：\(message)"
        case .cancelled: "操作已取消"
        case .internalError(let message): "内部错误：\(message)"
        case .confirmationDenied(let commandId): "已取消需要确认的命令：\(commandId)"
        }
    }
}

/// 工程元数据（Swift 友好投影，来源 `ProjectDto`）。
public struct EngineProject: Equatable, Hashable, Sendable {
    public let name: String
    public let path: String?
    public let crs: String?

    public init(_ dto: ProjectDto) {
        self.name = dto.name
        self.path = dto.path
        self.crs = dto.crs
    }

    public init(name: String, path: String?, crs: String?) {
        self.name = name
        self.path = path
        self.crs = crs
    }

    /// 坐标系变更后的新值（投影更新用，不修改原值）。
    func withCrs(_ crs: String?) -> EngineProject {
        EngineProject(name: name, path: path, crs: crs)
    }
}

/// 图层条目（Swift 友好投影，来源 `LayerDto`；数据本体由数据层/Rust 持有）。
public struct EngineLayer: Identifiable, Equatable, Hashable, Sendable {
    public let id: UInt64
    public let name: String
    public let source: String?
    public let symbol: String?
    public let visible: Bool

    public init(_ dto: LayerDto) {
        self.id = dto.id
        self.name = dto.name
        self.source = dto.source
        self.symbol = dto.symbol
        self.visible = dto.visible
    }

    public init(id: UInt64, name: String, source: String? = nil, symbol: String? = nil, visible: Bool = true) {
        self.id = id
        self.name = name
        self.source = source
        self.symbol = symbol
        self.visible = visible
    }

    /// 可见性变更后的新值（投影更新用，不修改原值）。
    func withVisible(_ visible: Bool) -> EngineLayer {
        EngineLayer(id: id, name: name, source: source, symbol: symbol, visible: visible)
    }
}

/// 选择状态投影：活动图层 + 各图层选中的要素 ID。
///
/// 与引擎 `Selection` 相同的规范化约定：要素 ID 升序去重、空列表不保留。
public struct EngineSelection: Equatable, Sendable {
    public let activeLayer: UInt64?
    public let selected: [UInt64: [UInt64]]

    public static let empty = EngineSelection(activeLayer: nil, selected: [:])

    public init(activeLayer: UInt64?, selected: [UInt64: [UInt64]]) {
        var normalized: [UInt64: [UInt64]] = [:]
        for (layerId, ids) in selected {
            let unique = Array(Set(ids)).sorted()
            if !unique.isEmpty {
                normalized[layerId] = unique
            }
        }
        self.activeLayer = activeLayer
        self.selected = normalized
    }

    public init(_ dto: SelectionDto) {
        var map: [UInt64: [UInt64]] = [:]
        for entry in dto.selected {
            map[entry.layerId] = entry.featureIds
        }
        self.init(activeLayer: dto.activeLayer, selected: map)
    }

    /// 选中要素总数。
    public var featureCount: Int {
        selected.values.reduce(0) { $0 + $1.count }
    }

    /// 指定图层选中的要素 ID（未选中返回空数组）。
    public func featureIDs(for layerId: UInt64) -> [UInt64] {
        selected[layerId] ?? []
    }

    /// 删除图层后的投影（与引擎 `LayerRemoved` 语义一致：清理该层选择，活动图层随之清空）。
    func removingLayer(_ layerId: UInt64) -> EngineSelection {
        var next = selected
        next.removeValue(forKey: layerId)
        let active = activeLayer == layerId ? nil : activeLayer
        return EngineSelection(activeLayer: active, selected: next)
    }
}

/// 视图状态投影（字段与引擎 `ViewState` / 相机一一对应）。
public struct EngineView: Equatable, Sendable {
    public let centerX: Double
    public let centerY: Double
    public let scale: Double
    public let rotation: Double
    public let viewportWidth: Double
    public let viewportHeight: Double

    public init(_ dto: ViewDto) {
        self.centerX = dto.centerX
        self.centerY = dto.centerY
        self.scale = dto.scale
        self.rotation = dto.rotation
        self.viewportWidth = dto.viewportWidth
        self.viewportHeight = dto.viewportHeight
    }
}

/// 历史栈摘要（Undo/Redo 菜单与按钮状态）。
public struct EngineHistory: Equatable, Sendable {
    public let canUndo: Bool
    public let undoLabel: String?
    public let canRedo: Bool
    public let redoLabel: String?
    public let undoDepth: Int
    public let redoDepth: Int

    public static let empty = EngineHistory(
        canUndo: false,
        undoLabel: nil,
        canRedo: false,
        redoLabel: nil,
        undoDepth: 0,
        redoDepth: 0
    )

    public init(_ dto: HistoryDto) {
        self.canUndo = dto.canUndo
        self.undoLabel = dto.undoLabel
        self.canRedo = dto.canRedo
        self.redoLabel = dto.redoLabel
        self.undoDepth = Int(dto.undoDepth)
        self.redoDepth = Int(dto.redoDepth)
    }

    public init(
        canUndo: Bool,
        undoLabel: String?,
        canRedo: Bool,
        redoLabel: String?,
        undoDepth: Int,
        redoDepth: Int
    ) {
        self.canUndo = canUndo
        self.undoLabel = undoLabel
        self.canRedo = canRedo
        self.redoLabel = redoLabel
        self.undoDepth = undoDepth
        self.redoDepth = redoDepth
    }
}

/// 命令参数字段（命令面板/表单用）。
public struct EngineParamField: Equatable, Hashable, Sendable {
    /// 字段名。
    public let name: String
    /// 类型标签：`string` / `integer` / `number` / `boolean` / `enum` / `array:<元素类型>`。
    public let kind: String
    /// 是否必填。
    public let required: Bool
    /// 缺省值 JSON 文本（`nil` 表示无缺省）。
    public let defaultJSON: String?
    /// 字段说明（可空）。
    public let description: String
    /// 枚举允许值（非枚举为空）。
    public let enumValues: [String]

    public init(_ dto: ParamFieldDto) {
        self.name = dto.name
        self.kind = dto.kind
        self.required = dto.required
        self.defaultJSON = dto.defaultJson
        self.description = dto.description
        self.enumValues = dto.enumValues
    }

    public init(
        name: String,
        kind: String,
        required: Bool = true,
        defaultJSON: String? = nil,
        description: String = "",
        enumValues: [String] = []
    ) {
        self.name = name
        self.kind = kind
        self.required = required
        self.defaultJSON = defaultJSON
        self.description = description
        self.enumValues = enumValues
    }

    /// 数组元素类型标签（非数组返回 `nil`）。
    public var arrayElementKind: String? {
        guard kind.hasPrefix("array:") else { return nil }
        return String(kind.dropFirst("array:".count))
    }

    /// 缺省值是否提供。
    public var hasDefault: Bool { defaultJSON != nil }
}

/// 命令元数据（菜单/命令面板/确认提示用）。
public struct EngineCommandInfo: Identifiable, Equatable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let description: String
    public let category: String
    public let icon: String?
    public let requiresConfirmation: Bool
    public let undoable: Bool
    /// 参数 schema 字段列表（顺序即表单顺序）。
    public let params: [EngineParamField]

    public init(_ dto: CommandInfoDto) {
        self.id = dto.id
        self.title = dto.title
        self.description = dto.description
        self.category = dto.category
        self.icon = dto.icon
        self.requiresConfirmation = dto.requiresConfirmation
        self.undoable = dto.undoable
        self.params = dto.params.map(EngineParamField.init)
    }

    public init(
        id: String,
        title: String,
        description: String = "",
        category: String,
        icon: String? = nil,
        requiresConfirmation: Bool = false,
        undoable: Bool = false,
        params: [EngineParamField] = []
    ) {
        self.id = id
        self.title = title
        self.description = description
        self.category = category
        self.icon = icon
        self.requiresConfirmation = requiresConfirmation
        self.undoable = undoable
        self.params = params
    }

    /// 必填参数。
    public var requiredParams: [EngineParamField] {
        params.filter(\.required)
    }
}

/// 命令执行结果：产生的事件、可选 JSON 返回值与最新历史摘要。
public struct EngineCommandResult: Equatable, Sendable {
    public let commandId: String
    public let events: [EngineEventDto]
    public let valueJSON: String?
    public let history: EngineHistory

    public init(_ dto: CommandResultDto) {
        self.commandId = dto.commandId
        self.events = dto.events
        self.valueJSON = dto.valueJson
        self.history = EngineHistory(dto.history)
    }
}

/// 撤销/重做结果。
public struct EngineHistoryResult: Equatable, Sendable {
    public let action: String
    public let label: String
    public let events: [EngineEventDto]
    public let history: EngineHistory

    public init(_ dto: HistoryResultDto) {
        self.action = dto.action
        self.label = dto.label
        self.events = dto.events
        self.history = EngineHistory(dto.history)
    }
}
