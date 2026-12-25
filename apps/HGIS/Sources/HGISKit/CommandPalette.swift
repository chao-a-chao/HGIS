import AppKit
import Foundation
import Observation
import SwiftUI

/// 命令面板中的可执行动作。
public enum CommandPaletteAction: Equatable, Sendable {
    /// 打开数据文件面板（对应 `layer.open_file` 的交互入口）。
    case openData
    /// 关于面板。
    case about
    /// 显示/隐藏停靠面板。
    case togglePanel(DockPanel)
    /// 重置停靠布局。
    case resetDock
    /// 恢复左右两列被隐藏的面板。
    case restorePanels
    /// 放大视图。
    case zoomIn
    /// 缩小视图。
    case zoomOut
    /// 重置视图。
    case resetView
    /// 重置旋转。
    case resetRotation
    /// 切换全屏。
    case toggleFullScreen
    /// 切换外观模式。
    case appearance(AppAppearance)
    /// 撤销。
    case undo
    /// 重做。
    case redo
    /// 经命令总线执行已注册的引擎命令。
    case engine(commandId: String)
}

/// 命令面板条目（引擎已注册命令或应用内置动作）。
public struct CommandPaletteEntry: Identifiable, Equatable, Sendable {
    public enum Source: String, Sendable {
        /// 来自引擎命令注册表。
        case engine
        /// 应用壳内置动作。
        case application
    }

    /// 稳定条目 ID（引擎命令即命令 ID，应用动作为 `app.*` / `panel.*` / `view.*` 等）。
    public let id: String
    /// 显示标题。
    public let title: String
    /// 副标题/说明。
    public let subtitle: String
    /// 分组中文名。
    public let category: String
    /// SF Symbol 图标名。
    public let icon: String
    /// 快捷键展示文本（如 `⌘O`）。
    public let shortcut: String?
    /// 附加搜索关键词。
    public let keywords: [String]
    /// 条目来源。
    public let source: Source
    /// 参数 schema（仅引擎命令）。
    public let fields: [EngineParamField]
    /// 是否需确认（仅引擎命令）。
    public let requiresConfirmation: Bool
    /// 是否可撤销（仅引擎命令）。
    public let undoable: Bool
    /// 动作。
    public let action: CommandPaletteAction

    public init(
        id: String,
        title: String,
        subtitle: String = "",
        category: String,
        icon: String,
        shortcut: String? = nil,
        keywords: [String] = [],
        source: Source = .application,
        fields: [EngineParamField] = [],
        requiresConfirmation: Bool = false,
        undoable: Bool = false,
        action: CommandPaletteAction
    ) {
        self.id = id
        self.title = title
        self.subtitle = subtitle
        self.category = category
        self.icon = icon
        self.shortcut = shortcut
        self.keywords = keywords
        self.source = source
        self.fields = fields
        self.requiresConfirmation = requiresConfirmation
        self.undoable = undoable
        self.action = action
    }

    /// 是否需要先填写参数表单（引擎命令存在必填字段）。
    public var requiresInput: Bool {
        guard action != .openData else { return false }
        return fields.contains { $0.required }
    }
}

/// 命令面板目录：合并引擎注册命令与应用动作，并集中维护快捷键展示文本。
public enum CommandPaletteCatalog {
    /// 快捷键展示文本（与 HGISApp 菜单快捷键保持一致）。
    public static let shortcuts: [String: String] = [
        "layer.open_file": "⌘O",
        "edit.undo": "⌘Z",
        "edit.redo": "⇧⌘Z",
        "view.zoomIn": "⌘=",
        "view.zoomOut": "⌘-",
        "view.resetView": "⌘0",
        "view.resetRotation": "⌥⌘R",
        "view.toggleFullScreen": "⌃⌘F",
    ]

    /// 引擎命令分类中文名。
    public static func categoryTitle(_ raw: String) -> String {
        switch raw.lowercased() {
        case "layer": "图层"
        case "view": "视图"
        case "project": "工程"
        case "edit": "编辑"
        case "analysis": "分析"
        default: raw.isEmpty ? "命令" : raw
        }
    }

    /// 引擎命令默认图标（元数据未指定图标时）。
    public static func defaultIcon(category: String) -> String {
        switch category.lowercased() {
        case "layer": "square.3.layers.3d"
        case "view": "map"
        case "project": "folder"
        default: "terminal"
        }
    }

    /// 由引擎命令元数据构建条目。
    public static func engineEntry(for info: EngineCommandInfo) -> CommandPaletteEntry {
        let category = categoryTitle(info.category)
        let subtitle = info.description.isEmpty ? "引擎命令 · \(info.id)" : info.description
        let isOpenFile = info.id == "layer.open_file"
        var keywords = [info.id, info.category, info.title]
        if isOpenFile {
            keywords.append(contentsOf: ["打开", "open", "导入", "数据", "shp", "gpkg", "geojson", "tif", "tiff"])
        }
        return CommandPaletteEntry(
            id: info.id,
            title: info.title,
            subtitle: subtitle,
            category: category,
            icon: info.icon ?? defaultIcon(category: info.category),
            shortcut: shortcuts[info.id],
            keywords: keywords,
            source: .engine,
            fields: isOpenFile ? [] : info.params,
            requiresConfirmation: info.requiresConfirmation,
            undoable: info.undoable,
            action: isOpenFile ? .openData : .engine(commandId: info.id)
        )
    }

    /// 应用壳内置命令（面板、视图、外观、撤销/重做与关于）。
    public static let applicationEntries: [CommandPaletteEntry] = {
        var entries: [CommandPaletteEntry] = []
        for panel in DockPanel.allCases {
            entries.append(CommandPaletteEntry(
                id: "panel.toggle.\(panel.rawValue)",
                title: "切换\(panel.title)",
                subtitle: "显示/隐藏停靠面板",
                category: "面板",
                icon: panel.systemImage,
                keywords: ["面板", "panel", "停靠", panel.rawValue],
                action: .togglePanel(panel)
            ))
        }
        entries.append(CommandPaletteEntry(
            id: "panel.reset",
            title: "重置面板布局",
            subtitle: "恢复默认停靠位置",
            category: "面板",
            icon: "rectangle.3.group",
            keywords: ["面板", "布局", "重置", "dock"],
            action: .resetDock
        ))
        entries.append(CommandPaletteEntry(
            id: "panel.restoreAll",
            title: "恢复全部面板",
            subtitle: "显示左右两列被隐藏的面板",
            category: "面板",
            icon: "rectangle.split.3x1",
            keywords: ["面板", "恢复", "dock"],
            action: .restorePanels
        ))
        entries.append(CommandPaletteEntry(
            id: "view.zoomIn",
            title: "放大",
            subtitle: "以视图中心放大 1.25 倍",
            category: "视图",
            icon: "plus.magnifyingglass",
            shortcut: shortcuts["view.zoomIn"],
            keywords: ["缩放", "zoom", "放大"],
            action: .zoomIn
        ))
        entries.append(CommandPaletteEntry(
            id: "view.zoomOut",
            title: "缩小",
            subtitle: "以视图中心缩小到 0.8 倍",
            category: "视图",
            icon: "minus.magnifyingglass",
            shortcut: shortcuts["view.zoomOut"],
            keywords: ["缩放", "zoom", "缩小"],
            action: .zoomOut
        ))
        entries.append(CommandPaletteEntry(
            id: "view.resetView",
            title: "重置视图",
            subtitle: "中心与缩放恢复默认",
            category: "视图",
            icon: "arrow.counterclockwise",
            shortcut: shortcuts["view.resetView"],
            keywords: ["视图", "缩放", "重置", "zoom"],
            action: .resetView
        ))
        entries.append(CommandPaletteEntry(
            id: "view.resetRotation",
            title: "重置旋转",
            subtitle: "地图旋转角归零（保留中心与缩放）",
            category: "视图",
            icon: "rotate.left",
            shortcut: shortcuts["view.resetRotation"],
            keywords: ["旋转", "rotation", "北向"],
            action: .resetRotation
        ))
        entries.append(CommandPaletteEntry(
            id: "view.toggleFullScreen",
            title: "切换全屏",
            subtitle: "进入或退出全屏显示",
            category: "视图",
            icon: "arrow.up.left.and.arrow.down.right",
            shortcut: shortcuts["view.toggleFullScreen"],
            keywords: ["全屏", "fullscreen"],
            action: .toggleFullScreen
        ))
        for mode in AppAppearance.allCases {
            entries.append(CommandPaletteEntry(
                id: "appearance.\(mode.rawValue)",
                title: "外观：\(mode.title)",
                subtitle: "切换应用深浅色外观",
                category: "外观",
                icon: mode.systemImage,
                keywords: ["外观", "主题", "深浅色", "appearance", mode.rawValue],
                action: .appearance(mode)
            ))
        }
        entries.append(CommandPaletteEntry(
            id: "edit.undo",
            title: "撤销",
            subtitle: "撤销最近一次可撤销操作",
            category: "编辑",
            icon: "arrow.uturn.backward",
            shortcut: shortcuts["edit.undo"],
            keywords: ["撤销", "undo", "回退"],
            action: .undo
        ))
        entries.append(CommandPaletteEntry(
            id: "edit.redo",
            title: "重做",
            subtitle: "重做最近一次撤销的操作",
            category: "编辑",
            icon: "arrow.uturn.forward",
            shortcut: shortcuts["edit.redo"],
            keywords: ["重做", "redo"],
            action: .redo
        ))
        entries.append(CommandPaletteEntry(
            id: "app.about",
            title: "关于 HGIS",
            subtitle: "版本、许可与项目链接",
            category: "应用",
            icon: "info.circle",
            keywords: ["关于", "about", "版本"],
            action: .about
        ))
        return entries
    }()

    /// 合并引擎命令条目与应用动作；若注册表尚未提供 `layer.open_file`，补充打开数据入口。
    public static func entries(commands: [EngineCommandInfo]) -> [CommandPaletteEntry] {
        var result = commands.map { engineEntry(for: $0) }
        var appEntries = applicationEntries
        if result.contains(where: { $0.action == .openData }) {
            appEntries.removeAll { $0.action == .openData }
        } else {
            appEntries.insert(CommandPaletteEntry(
                id: "layer.open_file",
                title: "打开数据文件",
                subtitle: "打开 SHP / GeoPackage / GeoJSON / GeoTIFF",
                category: "图层",
                icon: "folder.badge.plus",
                shortcut: shortcuts["layer.open_file"],
                keywords: ["打开", "open", "导入", "数据", "layer.open_file", "shp", "gpkg", "geojson", "tif", "tiff"],
                action: .openData
            ), at: 0)
        }
        result.append(contentsOf: appEntries)
        return result
    }
}

/// 命令搜索与排序（纯逻辑，便于测试）。
public enum CommandPaletteSearch {
    private static func isSubsequence(_ needle: String, of haystack: String) -> Bool {
        var iterator = haystack.makeIterator()
        for character in needle {
            var matched = false
            while let next = iterator.next() {
                if next == character {
                    matched = true
                    break
                }
            }
            if !matched { return false }
        }
        return true
    }

    private static func fieldScore(_ text: String, token: String) -> Int? {
        guard !text.isEmpty else { return nil }
        let lower = text.lowercased()
        if lower == token { return 1000 }
        if lower.hasPrefix(token) { return 700 }
        if lower.contains(token) { return 500 }
        if isSubsequence(token, of: lower) { return 220 }
        return nil
    }

    /// 单个条目的匹配得分（`nil` 表示不匹配）。多个空白分词须全部命中。
    public static func score(_ entry: CommandPaletteEntry, query: String) -> Int? {
        let tokens = query.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        guard !tokens.isEmpty else { return 0 }
        var total = 0
        for token in tokens {
            var best: Int?
            func consider(_ score: Int?) {
                guard let score else { return }
                best = max(best ?? 0, score)
            }
            consider(fieldScore(entry.title, token: token))
            consider(fieldScore(entry.id, token: token))
            consider(fieldScore(entry.category, token: token).map { $0 * 3 / 5 })
            consider(fieldScore(entry.subtitle, token: token).map { $0 / 2 })
            if entry.shortcut?.lowercased().contains(token) == true {
                consider(120)
            }
            for keyword in entry.keywords {
                consider(fieldScore(keyword, token: token).map { $0 * 2 / 3 })
            }
            guard let matched = best else { return nil }
            total += matched
        }
        return total
    }

    /// 排序：空查询时最近使用在前、其余保持目录顺序；有查询时按得分降序、最近使用优先、目录顺序兜底。
    public static func rank(
        _ entries: [CommandPaletteEntry],
        query: String,
        recentIDs: [String]
    ) -> [CommandPaletteEntry] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let recentRank: [String: Int] = Dictionary(
            uniqueKeysWithValues: recentIDs.enumerated().map { ($1, $0) }
        )
        if trimmed.isEmpty {
            var recent: [CommandPaletteEntry] = []
            var rest: [CommandPaletteEntry] = []
            let byID = Dictionary(uniqueKeysWithValues: entries.map { ($0.id, $0) })
            for id in recentIDs {
                if let entry = byID[id], !recent.contains(where: { $0.id == id }) {
                    recent.append(entry)
                }
            }
            for entry in entries where !recent.contains(where: { $0.id == entry.id }) {
                rest.append(entry)
            }
            return recent + rest
        }
        let order = Dictionary(uniqueKeysWithValues: entries.enumerated().map { ($1.id, $0) })
        let scored: [(entry: CommandPaletteEntry, score: Int)] = entries.compactMap { entry in
            guard let score = score(entry, query: trimmed) else { return nil }
            return (entry, score)
        }
        return scored.sorted { lhs, rhs in
            if lhs.score != rhs.score { return lhs.score > rhs.score }
            let lRecent = recentRank[lhs.entry.id] ?? Int.max
            let rRecent = recentRank[rhs.entry.id] ?? Int.max
            if lRecent != rRecent { return lRecent < rRecent }
            return (order[lhs.entry.id] ?? 0) < (order[rhs.entry.id] ?? 0)
        }.map(\.entry)
    }
}

/// 命令面板参数输入错误。
public enum CommandPaletteInputError: Error, LocalizedError, Equatable, Sendable {
    case missingField(name: String, label: String)
    case invalidValue(name: String, expected: String)

    public var errorDescription: String? {
        switch self {
        case .missingField(_, let label):
            "请填写\(label)"
        case .invalidValue(let name, let expected):
            "参数 \(name) 需要\(expected)"
        }
    }
}

/// 参数表单值 → 引擎 JSON 参数的解析（纯逻辑）。
public enum CommandPaletteParamBuilder {
    /// 字段展示标签。
    public static func label(for field: EngineParamField) -> String {
        let description = field.description.trimmingCharacters(in: .whitespacesAndNewlines)
        return description.isEmpty ? field.name : "\(description)（\(field.name)）"
    }

    /// 缺省输入文本（用于表单预填）。
    public static func defaultText(for field: EngineParamField) -> String {
        if let defaultJSON = field.defaultJSON {
            if let value = try? JSONSerialization.jsonObject(with: Data(defaultJSON.utf8), options: [.fragmentsAllowed]) {
                if let bool = value as? Bool { return bool ? "true" : "false" }
                if let string = value as? String { return string }
                if let number = value as? NSNumber { return number.stringValue }
                if let array = value as? [Any] {
                    return array.map { element in
                        if let string = element as? String { return string }
                        return "\(element)"
                    }.joined(separator: ",")
                }
            }
            return defaultJSON
        }
        if field.kind == "enum", let first = field.enumValues.first {
            return first
        }
        if field.kind == "boolean" {
            return "false"
        }
        return ""
    }

    /// 全部字段的初始值。
    public static func defaultValues(fields: [EngineParamField]) -> [String: String] {
        var values: [String: String] = [:]
        for field in fields {
            values[field.name] = defaultText(for: field)
        }
        return values
    }

    private static func parseScalar(_ raw: String, kind: String, name: String) throws -> Any {
        switch kind {
        case "string":
            return raw
        case "integer":
            guard let value = Int(raw) else {
                throw CommandPaletteInputError.invalidValue(name: name, expected: "整数")
            }
            return value
        case "number":
            guard let value = Double(raw), value.isFinite else {
                throw CommandPaletteInputError.invalidValue(name: name, expected: "数字")
            }
            return value
        case "boolean":
            switch raw.lowercased() {
            case "true", "1", "yes", "是":
                return true
            case "false", "0", "no", "否":
                return false
            default:
                throw CommandPaletteInputError.invalidValue(name: name, expected: "布尔值（true/false）")
            }
        default:
            return raw
        }
    }

    /// 把表单文本解析为参数对象（JSON 可编码的 Swift 值）；按 schema 校验类型与必填。
    public static func buildParams(
        fields: [EngineParamField],
        values: [String: String]
    ) throws -> [String: Any] {
        var params: [String: Any] = [:]
        for field in fields {
            let raw = (values[field.name] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if raw.isEmpty {
                if field.required {
                    throw CommandPaletteInputError.missingField(name: field.name, label: label(for: field))
                }
                continue
            }
            let kind = field.kind
            if let elementKind = field.arrayElementKind {
                let parts = raw
                    .split(whereSeparator: { $0 == "," || $0 == "，" || $0 == " " })
                    .map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }
                    .filter { !$0.isEmpty }
                if parts.isEmpty {
                    if field.required {
                        throw CommandPaletteInputError.missingField(name: field.name, label: label(for: field))
                    }
                    continue
                }
                params[field.name] = try parts.map { part in
                    try parseScalar(part, kind: elementKind, name: field.name)
                }
            } else if kind == "enum" {
                guard field.enumValues.contains(raw) else {
                    throw CommandPaletteInputError.invalidValue(
                        name: field.name,
                        expected: "可选值（\(field.enumValues.joined(separator: " / "))）"
                    )
                }
                params[field.name] = raw
            } else {
                params[field.name] = try parseScalar(raw, kind: kind, name: field.name)
            }
        }
        return params
    }
}

/// 命令面板控制器：搜索、最近使用、参数表单、执行与错误提示。
@MainActor
@Observable
public final class CommandPaletteController {
    /// 是否显示面板。
    public var isPresented = false
    /// 搜索文本。
    public var query = ""
    /// 当前选中项索引（过滤结果内）。
    public private(set) var selectedIndex = 0
    /// 等待填写参数的命令（非 `nil` 时面板显示参数表单）。
    public private(set) var pendingEntry: CommandPaletteEntry?
    /// 参数表单文本值。
    public var fieldValues: [String: String] = [:]
    /// 可读错误（搜索/表单/执行失败）。
    public var errorMessage: String?
    /// 最近使用的条目 ID（最新在前，最多 8 条）。
    public private(set) var recentIDs: [String]

    /// 全部条目（引擎注册命令 + 应用动作）。
    public let entries: [CommandPaletteEntry]

    /// 最近使用上限。
    public static let recentLimit = 8

    @ObservationIgnored private let store: EngineStore?
    @ObservationIgnored private let dock: DockLayout
    @ObservationIgnored private let mapInteraction: MapInteractionController
    @ObservationIgnored private let fileOpen: FileOpenController?
    @ObservationIgnored private let appearance: AppearanceStore
    @ObservationIgnored private let defaults: UserDefaults?
    @ObservationIgnored private let recentKey: String
    @ObservationIgnored private let confirmHandler: @MainActor (EngineCommandInfo) async -> Bool
    @ObservationIgnored private let openDataHandler: (@MainActor () -> Void)?
    @ObservationIgnored private var executing = false

    public init(
        store: EngineStore?,
        dock: DockLayout,
        mapInteraction: MapInteractionController,
        fileOpen: FileOpenController?,
        appearance: AppearanceStore,
        defaults: UserDefaults? = .standard,
        recentKey: String = "hgis.commandPalette.recent",
        openDataHandler: (@MainActor () -> Void)? = nil,
        confirmHandler: (@MainActor (EngineCommandInfo) async -> Bool)? = nil
    ) {
        self.store = store
        self.dock = dock
        self.mapInteraction = mapInteraction
        self.fileOpen = fileOpen
        self.appearance = appearance
        self.defaults = defaults
        self.recentKey = recentKey
        self.openDataHandler = openDataHandler
        self.confirmHandler = confirmHandler ?? { info in await Self.alertConfirm(info) }
        self.entries = CommandPaletteCatalog.entries(commands: store?.commands ?? [])
        let stored = defaults?.stringArray(forKey: recentKey) ?? []
        var seen = Set<String>()
        var cleaned: [String] = []
        for id in stored where !id.isEmpty && seen.insert(id).inserted {
            cleaned.append(id)
        }
        self.recentIDs = Array(cleaned.prefix(Self.recentLimit))
    }

    /// 按当前查询与最近使用排序后的结果。
    public var filteredEntries: [CommandPaletteEntry] {
        CommandPaletteSearch.rank(entries, query: query, recentIDs: recentIDs)
    }

    /// 当前高亮条目（无结果时为 `nil`）。
    public var selectedEntry: CommandPaletteEntry? {
        let list = filteredEntries
        guard !list.isEmpty else { return nil }
        return list[min(max(selectedIndex, 0), list.count - 1)]
    }

    /// 无结果提示文案。
    public static let noResultsTitle = "没有匹配的命令"
    /// 无结果建议文案。
    public static let noResultsHint = "试试搜索“打开”“缩放”“面板”或直接输入命令 ID（如 layer.add）"

    /// 显示面板并重置搜索与表单。
    public func show() {
        isPresented = true
        query = ""
        selectedIndex = 0
        pendingEntry = nil
        fieldValues = [:]
        errorMessage = nil
    }

    /// 关闭面板并清理临时状态。
    public func close() {
        isPresented = false
        query = ""
        selectedIndex = 0
        pendingEntry = nil
        fieldValues = [:]
        errorMessage = nil
    }

    /// ⌘K 切换显示。
    public func toggle() {
        if isPresented { close() } else { show() }
    }

    /// 更新搜索文本（重置选中项与错误）。
    public func setQuery(_ value: String) {
        query = value
        selectedIndex = 0
        errorMessage = nil
    }

    /// 在结果列表中移动选中项（循环）。
    public func moveSelection(_ delta: Int) {
        guard pendingEntry == nil else { return }
        let list = filteredEntries
        guard !list.isEmpty else {
            selectedIndex = 0
            return
        }
        selectedIndex = (selectedIndex + delta + list.count) % list.count
    }

    /// 执行当前选中项（参数表单已打开时改为提交表单）。
    public func activateSelected() async {
        if pendingEntry != nil {
            await submitPending()
            return
        }
        guard let entry = selectedEntry else { return }
        await activate(entry)
    }

    /// 激活条目：需要参数时打开表单，否则立即执行。
    public func activate(_ entry: CommandPaletteEntry) async {
        guard !executing else { return }
        if entry.requiresInput {
            pendingEntry = entry
            fieldValues = CommandPaletteParamBuilder.defaultValues(fields: entry.fields)
            errorMessage = nil
            return
        }
        await execute(entry, params: [:])
    }

    /// 提交参数表单并执行。
    public func submitPending() async {
        guard let entry = pendingEntry, !executing else { return }
        let params: [String: Any]
        do {
            params = try CommandPaletteParamBuilder.buildParams(fields: entry.fields, values: fieldValues)
        } catch {
            errorMessage = Self.describe(error)
            return
        }
        await execute(entry, params: params)
    }

    /// 返回命令列表（放弃参数表单）。
    public func cancelPending() {
        pendingEntry = nil
        fieldValues = [:]
        errorMessage = nil
    }

    /// 更新单个表单字段。
    public func setFieldValue(_ name: String, _ value: String) {
        fieldValues[name] = value
        errorMessage = nil
    }

    /// 清除错误提示。
    public func clearError() {
        errorMessage = nil
    }

    /// 记录一次成功使用（置顶去重、裁剪并持久化）。
    public func recordUse(_ id: String) {
        var next = recentIDs.filter { $0 != id }
        next.insert(id, at: 0)
        recentIDs = Array(next.prefix(Self.recentLimit))
        defaults?.set(recentIDs, forKey: recentKey)
    }

    // MARK: - 执行

    private func execute(_ entry: CommandPaletteEntry, params: [String: Any]) async {
        executing = true
        defer { executing = false }

        switch entry.action {
        case .openData:
            if let openDataHandler {
                openDataHandler()
            } else if let fileOpen {
                fileOpen.openPanel()
            } else {
                errorMessage = "引擎尚未就绪，暂时无法打开数据文件"
                return
            }
        case .engine(let commandId):
            guard let store else {
                errorMessage = "引擎尚未就绪，无法执行命令"
                return
            }
            do {
                try await store.executeWithConfirmation(commandId, params: params) { info in
                    await self.confirmHandler(info)
                }
                store.flushPendingEvents()
            } catch {
                errorMessage = Self.describe(error)
                return
            }
        case .about:
            AboutPanel.show()
        case .togglePanel(let panel):
            dock.toggle(panel)
        case .resetDock:
            dock.reset()
        case .restorePanels:
            dock.restore(.left)
            dock.restore(.right)
        case .zoomIn:
            mapInteraction.zoom(by: 1.25)
        case .zoomOut:
            mapInteraction.zoom(by: 0.8)
        case .resetView:
            mapInteraction.resetView()
        case .resetRotation:
            mapInteraction.resetRotation()
        case .toggleFullScreen:
            NSApp.keyWindow?.toggleFullScreen(nil)
        case .appearance(let mode):
            appearance.selection = mode
        case .undo:
            guard let store else {
                errorMessage = "引擎尚未就绪，无法撤销"
                return
            }
            do {
                guard try store.undo() != nil else {
                    errorMessage = "没有可撤销的操作"
                    return
                }
                store.flushPendingEvents()
            } catch {
                errorMessage = Self.describe(error)
                return
            }
        case .redo:
            guard let store else {
                errorMessage = "引擎尚未就绪，无法重做"
                return
            }
            do {
                guard try store.redo() != nil else {
                    errorMessage = "没有可重做的操作"
                    return
                }
                store.flushPendingEvents()
            } catch {
                errorMessage = Self.describe(error)
                return
            }
        }

        recordUse(entry.id)
        close()
    }

    /// 破坏性引擎命令的默认确认框。
    private static func alertConfirm(_ info: EngineCommandInfo) async -> Bool {
        let alert = NSAlert()
        alert.messageText = "确认执行“\(info.title)”？"
        alert.informativeText = info.description.isEmpty
            ? "命令：\(info.id)"
            : "\(info.description)\n命令：\(info.id)"
        alert.alertStyle = .warning
        alert.addButton(withTitle: "执行")
        alert.addButton(withTitle: "取消")
        return alert.runModal() == .alertFirstButtonReturn
    }

    static func describe(_ error: Error) -> String {
        if let localized = error as? LocalizedError, let description = localized.errorDescription {
            return description
        }
        return error.localizedDescription
    }
}

/// 菜单命令与工具栏通过聚焦场景值访问当前窗口的命令面板控制器。
private struct CommandPaletteFocusedKey: FocusedValueKey {
    typealias Value = CommandPaletteController
}

extension FocusedValues {
    public var commandPalette: CommandPaletteController? {
        get { self[CommandPaletteFocusedKey.self] }
        set { self[CommandPaletteFocusedKey.self] = newValue }
    }
}
