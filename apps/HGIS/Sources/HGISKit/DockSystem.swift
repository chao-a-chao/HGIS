import AppKit
import SwiftUI

/// 停靠位置：左侧栏、右侧检查器或隐藏（关闭）。
public enum DockPosition: String, CaseIterable, Identifiable, Hashable, Sendable {
    case left
    case right
    case hidden

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .left: "左侧"
        case .right: "右侧"
        case .hidden: "隐藏"
        }
    }

    public var systemImage: String {
        switch self {
        case .left: "sidebar.left"
        case .right: "sidebar.right"
        case .hidden: "xmark.square"
        }
    }

    /// 只有左右两侧是可停靠的可见列。
    public var isVisibleColumn: Bool { self != .hidden }
}

/// 可停靠面板（目录、工具箱、属性表）；地图画布始终作为主内容区。
public enum DockPanel: String, CaseIterable, Identifiable, Hashable, Sendable {
    case toc
    case catalog
    case toolbox
    case table

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .toc: "内容列表"
        case .catalog: "目录"
        case .toolbox: "工具箱"
        case .table: "属性表"
        }
    }

    public var systemImage: String {
        switch self {
        case .toc: "list.bullet.indent"
        case .catalog: "folder"
        case .toolbox: "wrench.and.screwdriver"
        case .table: "tablecells"
        }
    }

    public var placeholder: String {
        switch self {
        case .toc: "图层列表（TOC）"
        case .catalog: "目录窗格将在 T0053 实现"
        case .toolbox: "工具箱将在 T2025 实现"
        case .table: "属性表将在 T1040 实现"
        }
    }

    /// 与侧边栏入口 `SidebarItem` 的映射（TOC 无对应旧入口）。
    public var sidebarItem: SidebarItem? {
        switch self {
        case .toc: nil
        case .catalog: .catalog
        case .toolbox: .toolbox
        case .table: .table
        }
    }

    /// 把拖拽载荷还原为面板。
    public init?(dragIdentifier: String) {
        self.init(rawValue: dragIdentifier)
    }
}

/// 停靠布局：记录每个面板的停靠位置并持久化到 UserDefaults。
/// 支持拖拽停靠（`drop(identifier:to:)`）、显隐切换（保留最近停靠侧）与重置。
@MainActor
public final class DockLayout: ObservableObject {
    public static let defaultPositions: [DockPanel: DockPosition] = [
        .toc: .left,
        .catalog: .left,
        .toolbox: .left,
        .table: .right,
    ]

    @Published public private(set) var positions: [DockPanel: DockPosition]
    /// 面板隐藏前所在的可见列，用于再次显示时恢复。
    private var lastVisible: [DockPanel: DockPosition]

    private let defaults: UserDefaults?
    private let keyPrefix: String

    public init(defaults: UserDefaults? = .standard, keyPrefix: String = "hgis.dock.") {
        self.defaults = defaults
        self.keyPrefix = keyPrefix
        var loaded = Self.defaultPositions
        var last: [DockPanel: DockPosition] = [:]
        for panel in DockPanel.allCases {
            if let raw = defaults?.string(forKey: keyPrefix + panel.rawValue),
               let pos = DockPosition(rawValue: raw) {
                loaded[panel] = pos
            }
            let fallback = Self.defaultPositions[panel] ?? .left
            last[panel] = fallback == .hidden ? .left : fallback
            if let loadedPos = loaded[panel], loadedPos.isVisibleColumn {
                last[panel] = loadedPos
            }
        }
        self.positions = loaded
        self.lastVisible = last
    }

    public func position(of panel: DockPanel) -> DockPosition {
        positions[panel] ?? .left
    }

    /// 指定列中的面板，顺序与 `DockPanel.allCases` 一致。
    public func panels(in position: DockPosition) -> [DockPanel] {
        DockPanel.allCases.filter { self.position(of: $0) == position }
    }

    public func isVisible(_ panel: DockPanel) -> Bool {
        position(of: panel).isVisibleColumn
    }

    /// 是否至少有一个面板停靠在可见列。
    public func hasVisiblePanels(in position: DockPosition) -> Bool {
        !panels(in: position).isEmpty
    }

    @discardableResult
    public func move(_ panel: DockPanel, to position: DockPosition) -> Bool {
        guard positions[panel] != position else { return false }
        positions[panel] = position
        if position.isVisibleColumn { lastVisible[panel] = position }
        save(panel)
        return true
    }

    /// 拖放入口：把拖拽载荷（面板 rawValue）停靠到指定位置。
    @discardableResult
    public func drop(identifier: String, to position: DockPosition) -> Bool {
        guard let panel = DockPanel(dragIdentifier: identifier) else { return false }
        return move(panel, to: position)
    }

    /// 关闭/恢复面板：隐藏后再次切换会回到上次停靠的可见列。
    @discardableResult
    public func toggle(_ panel: DockPanel) -> Bool {
        if position(of: panel) == .hidden {
            return move(panel, to: lastVisible[panel] ?? .left)
        }
        return move(panel, to: .hidden)
    }

    /// 隐藏一侧的全部面板（用于折叠整列）。
    public func hide(_ position: DockPosition) {
        guard position.isVisibleColumn else { return }
        for panel in panels(in: position) {
            move(panel, to: .hidden)
        }
    }

    /// 恢复指定列中最近被隐藏的面板。
    public func restore(_ position: DockPosition) {
        guard position.isVisibleColumn else { return }
        for panel in DockPanel.allCases where self.position(of: panel) == .hidden && lastVisible[panel] == position {
            move(panel, to: position)
        }
    }

    public func reset() {
        for panel in DockPanel.allCases {
            let fallback = Self.defaultPositions[panel] ?? .left
            let visibleFallback = fallback.isVisibleColumn ? fallback : .left
            positions[panel] = fallback
            lastVisible[panel] = visibleFallback
            save(panel)
        }
    }

    private func save(_ panel: DockPanel) {
        guard let defaults else { return }
        defaults.set(position(of: panel).rawValue, forKey: keyPrefix + panel.rawValue)
    }
}

/// 外观模式：跟随系统 / 浅色 / 深色。
public enum AppAppearance: String, CaseIterable, Identifiable, Hashable, Sendable {
    case system
    case light
    case dark

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .system: "跟随系统"
        case .light: "浅色"
        case .dark: "深色"
        }
    }

    public var systemImage: String {
        switch self {
        case .system: "circle.lefthalf.filled"
        case .light: "sun.max"
        case .dark: "moon"
        }
    }

    public var nsAppearance: NSAppearance? {
        switch self {
        case .system: nil
        case .light: NSAppearance(named: .aqua)
        case .dark: NSAppearance(named: .darkAqua)
        }
    }

    public var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }
}

/// 外观状态：切换时立即应用到全部窗口并持久化。
@MainActor
public final class AppearanceStore: ObservableObject {
    @Published public var selection: AppAppearance {
        didSet {
            guard selection != oldValue else { return }
            apply()
            defaults?.set(selection.rawValue, forKey: key)
        }
    }

    private let defaults: UserDefaults?
    private let key: String

    public init(defaults: UserDefaults? = .standard, key: String = "hgis.appearance") {
        self.defaults = defaults
        self.key = key
        let raw = defaults?.string(forKey: key) ?? AppAppearance.system.rawValue
        self.selection = AppAppearance(rawValue: raw) ?? .system
        apply()
    }

    public func apply() {
        NSApp?.appearance = selection.nsAppearance
    }
}

/// 磨砂材质背景（NSVisualEffectView），用于侧栏、检查器与卡片。
public struct VisualEffectBackground: NSViewRepresentable {
    public var material: NSVisualEffectView.Material
    public var blendingMode: NSVisualEffectView.BlendingMode
    public var state: NSVisualEffectView.State

    public init(
        material: NSVisualEffectView.Material = .sidebar,
        blendingMode: NSVisualEffectView.BlendingMode = .behindWindow,
        state: NSVisualEffectView.State = .followsWindowActiveState
    ) {
        self.material = material
        self.blendingMode = blendingMode
        self.state = state
    }

    public func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = material
        view.blendingMode = blendingMode
        view.state = state
        view.isEmphasized = true
        return view
    }

    public func updateNSView(_ nsView: NSVisualEffectView, context: Context) {
        nsView.material = material
        nsView.blendingMode = blendingMode
        nsView.state = state
    }
}

/// 配置宿主窗口：透明标题栏 + fullSizeContentView + 全屏 + 多窗口标签。
public struct WindowConfigurator: NSViewRepresentable {
    public init() {}

    public func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async { configure(view.window) }
        return view
    }

    public func updateNSView(_ nsView: NSView, context: Context) {
        DispatchQueue.main.async { configure(nsView.window) }
    }

    private func configure(_ window: NSWindow?) {
        guard let window else { return }
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.styleMask.insert(.fullSizeContentView)
        window.collectionBehavior.insert(.fullScreenPrimary)
        window.tabbingMode = .preferred
        window.isRestorable = true
    }
}

/// 把当前窗口的停靠布局暴露给菜单栏命令。
private struct DockLayoutFocusedKey: FocusedValueKey {
    typealias Value = DockLayout
}

extension FocusedValues {
    public var dockLayout: DockLayout? {
        get { self[DockLayoutFocusedKey.self] }
        set { self[DockLayoutFocusedKey.self] = newValue }
    }
}