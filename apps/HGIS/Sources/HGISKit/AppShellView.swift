import AppKit
import SwiftUI

/// 应用元信息（版本、名称）。
public enum AppInfo {
    public static let name = "HGIS"
    public static let tagline = "macOS 原生 GIS"

    public static var version: String {
        let short = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        return short ?? "0.1.0"
    }
}

/// 侧边栏入口（保留与停靠面板的兼容映射）。
public enum SidebarItem: String, CaseIterable, Identifiable, Hashable, Sendable {
    case map
    case catalog
    case toolbox
    case table

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .map: "地图"
        case .catalog: "目录"
        case .toolbox: "工具箱"
        case .table: "属性表"
        }
    }

    public var systemImage: String {
        switch self {
        case .map: "map"
        case .catalog: "folder"
        case .toolbox: "wrench.and.screwdriver"
        case .table: "tablecells"
        }
    }

    public var placeholder: String {
        switch self {
        case .map: "地图画布（wgpu / Metal）"
        case .catalog: "目录窗格将在 T0051 实现"
        case .toolbox: "工具箱将在 T2025 实现"
        case .table: "属性表将在 T1040 实现"
        }
    }
}

/// 应用主壳：主内容地图画布 + 左右可拖拽停靠面板列 + 底部状态栏 + 工具栏。
public struct AppShellView: View {
    @StateObject private var telemetry = CanvasTelemetry()
    @StateObject private var dock: DockLayout
    @StateObject private var appearance: AppearanceStore
    @State private var store: EngineStore?
    @State private var mapInteraction: MapInteractionController
    @State private var fileOpen: FileOpenController
    @State private var commandPalette: CommandPaletteController

    @MainActor
    public init(appearance: AppearanceStore? = nil) {
        let dockLayout = DockLayout()
        let appearanceStore = appearance ?? AppearanceStore()
        _dock = StateObject(wrappedValue: dockLayout)
        _appearance = StateObject(wrappedValue: appearanceStore)
        let store = try? EngineStore()
        _store = State(initialValue: store)
        let interaction = MapInteractionController(store: store)
        _mapInteraction = State(initialValue: interaction)
        let fileOpenController = FileOpenController(store: store)
        _fileOpen = State(initialValue: fileOpenController)
        _commandPalette = State(initialValue: CommandPaletteController(
            store: store,
            dock: dockLayout,
            mapInteraction: interaction,
            fileOpen: fileOpenController,
            appearance: appearanceStore
        ))
    }

    public var body: some View {
        ZStack {
            VisualEffectBackground(material: .underWindowBackground)
                .ignoresSafeArea()
            VStack(spacing: 0) {
                DockWorkspaceView(
                    telemetry: telemetry,
                    dock: dock,
                    store: store,
                    interaction: mapInteraction
                )
                Divider()
                StatusBar(telemetry: telemetry, store: store, interaction: mapInteraction)
            }
            .dropDestination(for: URL.self) { urls, _ in
                guard !urls.isEmpty else { return false }
                fileOpen.open(urls: urls)
                return true
            }
            if commandPalette.isPresented {
                CommandPaletteOverlay(controller: commandPalette)
                    .zIndex(10)
            }
        }
        .background(WindowConfigurator())
        .preferredColorScheme(appearance.selection.colorScheme)
        .navigationTitle(AppInfo.name)
        .focusedSceneValue(\.dockLayout, dock)
        .focusedSceneValue(\.mapInteraction, mapInteraction)
        .focusedSceneValue(\.fileOpen, fileOpen)
        .focusedSceneValue(\.commandPalette, commandPalette)
        .onAppear {
            FileOpenRouter.shared.register { urls in
                fileOpen.open(urls: urls)
            }
        }
        .alert(
            "无法打开数据文件",
            isPresented: Binding(
                get: { fileOpen.errorMessage != nil },
                set: { presented in
                    if !presented { fileOpen.clearError() }
                }
            )
        ) {
            Button("好", role: .cancel) {}
        } message: {
            Text(fileOpen.errorMessage ?? "")
        }
        .toolbar {
            ToolbarItem(placement: .navigation) {
                Button {
                    toggleLeftColumn()
                } label: {
                    Label("侧栏", systemImage: "sidebar.left")
                }
                .help("折叠/展开左侧面板")
            }
            ToolbarItemGroup(placement: .primaryAction) {
                Menu {
                    ForEach(DockPanel.allCases) { panel in
                        Button {
                            dock.toggle(panel)
                        } label: {
                            Label(
                                (dock.isVisible(panel) ? "隐藏" : "显示") + panel.title,
                                systemImage: dock.isVisible(panel) ? "checkmark" : panel.systemImage
                            )
                        }
                    }
                    Divider()
                    Button("重置布局") { dock.reset() }
                    Button("恢复左侧面板") { dock.restore(.left) }
                    Button("恢复右侧面板") { dock.restore(.right) }
                } label: {
                    Label("面板", systemImage: "rectangle.3.group")
                }
                .help("面板停靠与显隐")
                Menu {
                    ForEach(AppAppearance.allCases) { mode in
                        Button {
                            appearance.selection = mode
                        } label: {
                            Label(
                                mode.title,
                                systemImage: appearance.selection == mode ? "checkmark" : mode.systemImage
                            )
                        }
                    }
                } label: {
                    Label("外观", systemImage: appearance.selection.systemImage)
                }
                .help("深浅色外观")
                Button {
                    telemetry.showHUD.toggle()
                } label: {
                    Label("HUD", systemImage: "gauge")
                }
                .help("显示/隐藏性能 HUD")
                Button {
                    commandPalette.toggle()
                } label: {
                    Label("命令面板", systemImage: "command")
                }
                .help("命令面板（⌘K）")
                Button {
                    fileOpen.openPanel()
                } label: {
                    Label("打开数据", systemImage: "folder.badge.plus")
                }
                .help("打开数据文件（SHP、GeoPackage、GeoJSON、GeoTIFF）")
            }
        }
    }

    private func toggleLeftColumn() {
        if dock.hasVisiblePanels(in: .left) {
            dock.hide(.left)
        } else {
            dock.restore(.left)
        }
    }
}

/// 工作区：左侧停靠列 | 地图画布 | 右侧停靠列。
struct DockWorkspaceView: View {
    @ObservedObject var telemetry: CanvasTelemetry
    @ObservedObject var dock: DockLayout
    var store: EngineStore?
    var interaction: MapInteractionController?

    var body: some View {
        HSplitView {
            if dock.hasVisiblePanels(in: .left) {
                DockColumnView(position: .left, dock: dock, store: store)
                    .frame(minWidth: 200, idealWidth: 250, maxWidth: 360)
            }
            ZStack(alignment: .topTrailing) {
                MapCanvasRepresentable(telemetry: telemetry, interaction: interaction)
                HudOverlay(telemetry: telemetry)
            }
            .frame(minWidth: 360, maxWidth: .infinity, maxHeight: .infinity)
            if dock.hasVisiblePanels(in: .right) {
                DockColumnView(position: .right, dock: dock, store: store)
                    .frame(minWidth: 200, idealWidth: 260, maxWidth: 380)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

/// 停靠列：磨砂背景 + 接收拖拽停靠的面板堆叠。
struct DockColumnView: View {
    let position: DockPosition
    @ObservedObject var dock: DockLayout
    var store: EngineStore?
    @State private var isTargeted = false

    var body: some View {
        let panels = dock.panels(in: position)
        VStack(spacing: 0) {
            ForEach(Array(panels.enumerated()), id: \.element.id) { index, panel in
                DockPanelCard(panel: panel, position: position, dock: dock, store: store)
                if index < panels.count - 1 { Divider() }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(
            VisualEffectBackground(material: position == .left ? .sidebar : .underWindowBackground)
                .ignoresSafeArea()
        )
        .overlay {
            if isTargeted {
                RoundedRectangle(cornerRadius: 8)
                    .stroke(Color.accentColor, lineWidth: 2)
                    .padding(4)
                    .allowsHitTesting(false)
            }
        }
        .dropDestination(for: String.self) { items, _ in
            var changed = false
            for item in items where dock.drop(identifier: item, to: position) {
                changed = true
            }
            return changed
        } isTargeted: { isTargeted = $0 }
    }
}

/// 单个可停靠面板卡片：标题栏可拖拽到另一列停靠，菜单可切换停靠侧/关闭。
struct DockPanelCard: View {
    let panel: DockPanel
    let position: DockPosition
    @ObservedObject var dock: DockLayout
    var store: EngineStore?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Image(systemName: panel.systemImage)
                    .foregroundStyle(.secondary)
                Text(panel.title)
                    .font(.headline)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Menu {
                    ForEach([DockPosition.left, .right]) { target in
                        Button {
                            dock.move(panel, to: target)
                        } label: {
                            Label("停靠到\(target.title)", systemImage: target.systemImage)
                        }
                        .disabled(target == position)
                    }
                    Divider()
                    Button {
                        dock.toggle(panel)
                    } label: {
                        Label("关闭面板", systemImage: "xmark")
                    }
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .foregroundStyle(.secondary)
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("面板停靠选项")
                Button {
                    dock.toggle(panel)
                } label: {
                    Image(systemName: "xmark")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.borderless)
                .help("关闭面板")
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.bar)
            .contentShape(Rectangle())
            .draggable(panel.rawValue) {
                Label(panel.title, systemImage: panel.systemImage)
                    .padding(6)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
            }
            .help("拖拽面板标题到另一侧停靠")
            Divider()
            panelContent
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(panel.title)面板")
    }

    @ViewBuilder
    private var panelContent: some View {
        if panel == .toc {
            if let store {
                TOCView(store: store)
            } else {
                placeholderContent
            }
        } else {
            ScrollView {
                placeholderContent
            }
        }
    }

    private var placeholderContent: some View {
        VStack(spacing: 10) {
            Image(systemName: panel.systemImage)
                .font(.system(size: 32, weight: .regular))
                .foregroundStyle(.tertiary)
            Text(panel.title)
                .font(.title3.weight(.medium))
            Text(panel.placeholder)
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .padding(24)
        .frame(maxWidth: .infinity)
    }
}

struct SidebarFooter: View {
    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "circle.fill")
                .font(.system(size: 6))
                .foregroundStyle(.secondary)
            Text("未打开工程")
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }
}

struct ContentPlaceholder: View {
    let item: SidebarItem

    var body: some View {
        ZStack {
            Color(nsColor: .underPageBackgroundColor)
            VStack(spacing: 12) {
                Image(systemName: item.systemImage)
                    .font(.system(size: 40, weight: .regular))
                    .foregroundStyle(.tertiary)
                Text(item.title)
                    .font(.title3.weight(.medium))
                Text(item.placeholder)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            .padding(40)
        }
    }
}

/// 状态栏：CRS、光标坐标、比例尺（比率 + 图形比例尺）、旋转角、画布/帧率与后端信息。
struct StatusBar: View {
    @ObservedObject var telemetry: CanvasTelemetry
    var store: EngineStore?
    var interaction: MapInteractionController?

    var body: some View {
        let crs = store?.project.crs
        let camera = interaction?.camera ?? store.map { MapCamera($0.view) } ?? MapCamera()
        let coordinate = interaction?.cursorWorld.map {
            MapStatusModel.coordinateText(world: $0, crs: crs)
        } ?? "—"
        let ratio = MapStatusModel.scaleRatioText(
            scale: camera.scale,
            crs: crs,
            centerY: camera.centerY
        ) ?? "—"
        let scaleBar = MapStatusModel.scaleBar(
            scale: camera.scale,
            crs: crs,
            centerY: camera.centerY
        )
        HStack(spacing: 12) {
            Text("CRS: \(MapStatusModel.crsLabel(crs))")
                .lineLimit(1)
            Text("比例尺: \(ratio)")
                .monospacedDigit()
                .lineLimit(1)
            if let scaleBar {
                ScaleBarIndicator(bar: scaleBar)
            }
            Text("坐标: \(coordinate)")
                .monospacedDigit()
                .lineLimit(1)
                .truncationMode(.tail)
            if abs(camera.rotation) > 1e-9 {
                Text("旋转: \(MapStatusModel.rotationText(radians: camera.rotation))")
                    .monospacedDigit()
                    .lineLimit(1)
            }
            if telemetry.width > 0, telemetry.height > 0 {
                Text("画布: \(telemetry.width)×\(telemetry.height) @\(String(format: "%.1fx", telemetry.scaleFactor))")
                    .lineLimit(1)
            }
            if telemetry.isRendering {
                Text(String(format: "%.1f fps", telemetry.averageFPS))
                    .monospacedDigit()
                Text(String(format: "帧 %.2f ms", telemetry.frameTimeMS))
                    .monospacedDigit()
            } else {
                Text("GPU: —")
            }
            if let error = telemetry.errorMessage {
                Text("渲染错误: \(error)")
                    .foregroundStyle(.red)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            Spacer(minLength: 4)
            Text(telemetry.adapter.isEmpty ? "就绪" : "\(telemetry.backend) · \(telemetry.adapter)")
                .lineLimit(1)
                .truncationMode(.middle)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(.bar)
    }
}

/// 图形比例尺：线段长度与当前缩放下的实际距离对应。
struct ScaleBarIndicator: View {
    let bar: MapScaleBar

    var body: some View {
        HStack(spacing: 4) {
            Text(bar.label)
                .font(.system(size: 10))
                .monospacedDigit()
                .foregroundStyle(.tertiary)
                .fixedSize()
            ZStack(alignment: .bottom) {
                Rectangle()
                    .fill(Color.secondary.opacity(0.65))
                    .frame(width: max(bar.points, 12), height: 2)
                HStack {
                    Rectangle().frame(width: 1, height: 5)
                    Spacer()
                    Rectangle().frame(width: 1, height: 5)
                }
                .foregroundStyle(Color.secondary.opacity(0.65))
                .frame(width: max(bar.points, 12), height: 5, alignment: .bottom)
            }
            .frame(height: 6, alignment: .bottom)
        }
        .help("图上比例尺：\(bar.label)")
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("图形比例尺 \(bar.label)")
    }
}

/// 兼容旧入口：设置窗口现展示版本、许可与项目链接（见 ``SettingsView``）。
public struct SettingsPlaceholderView: View {
    public init() {}

    public var body: some View {
        SettingsView()
    }
}

/// 关于面板（先使用系统标准面板，后续按发布规范替换为原生关于窗口）。
public enum AboutPanel {
    @MainActor
    public static func show() {
        let credits = NSAttributedString(
            string: "\(AppInfo.name) \(AppInfo.version)\n\(AppInfo.tagline)",
            attributes: [.font: NSFont.systemFont(ofSize: 11)]
        )
        NSApp.orderFrontStandardAboutPanel(options: [.credits: credits])
    }
}