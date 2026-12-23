import AppKit
import SwiftUI

/// 应用元信息（版本、名称）。后续 T0004 接入 Rust 引擎后由桥接层提供。
public enum AppInfo {
    public static let name = "HGIS"
    public static let tagline = "macOS 原生 GIS"

    public static var version: String {
        let short = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        return short ?? "0.1.0"
    }
}

/// 侧边栏入口（T0003 仅占位，后续按模块接入真实视图）。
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
        case .map: "地图画布将在 T0030 接入 Metal 渲染"
        case .catalog: "目录窗格将在 T0051 实现"
        case .toolbox: "工具箱将在 T2025 实现"
        case .table: "属性表将在 T1040 实现"
        }
    }
}

/// 应用主壳：原生侧边栏（磨砂）+ 内容区 + 底部状态栏。
public struct AppShellView: View {
    @State private var selection: SidebarItem? = .map

    public init() {}

    public var body: some View {
        NavigationSplitView {
            List(SidebarItem.allCases, selection: $selection) { item in
                Label(item.title, systemImage: item.systemImage)
                    .tag(item)
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 200, ideal: 240, max: 320)
            .safeAreaInset(edge: .bottom) {
                SidebarFooter()
            }
        } detail: {
            VStack(spacing: 0) {
                Group {
                    switch selection ?? .map {
                    case .map:
                        MapCanvasPlaceholder()
                    default:
                        ContentPlaceholder(item: selection ?? .map)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                Divider()
                StatusBar()
            }
        }
        .navigationTitle(AppInfo.name)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button {
                    // T0053 接入打开面板
                } label: {
                    Label("打开数据", systemImage: "folder.badge.plus")
                }
                .disabled(true)
                .help("打开数据（T0053 实现）")
            }
        }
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

struct MapCanvasPlaceholder: View {
    var body: some View {
        ZStack {
            Color(nsColor: .underPageBackgroundColor)
            VStack(spacing: 14) {
                Image(systemName: "map")
                    .font(.system(size: 44, weight: .regular))
                    .foregroundStyle(.tertiary)
                Text("还没有打开数据")
                    .font(.title3.weight(.medium))
                Text("把 Shapefile、GeoPackage、GeoJSON 或 GeoTIFF 拖到窗口里")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Text("数据打开与 Metal 画布将在 T0030 / T0053 接入")
                    .font(.caption)
                    .foregroundStyle(.tertiary)
            }
            .padding(40)
        }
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

struct StatusBar: View {
    var body: some View {
        HStack(spacing: 16) {
            Text("CRS: 未设置")
            Text("比例尺: —")
            Text("坐标: —")
            Spacer()
            Text("就绪")
                .foregroundStyle(.secondary)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(.horizontal, 12)
        .padding(.vertical, 5)
        .background(.bar)
    }
}

/// 设置窗口占位（T0005/T0050 接入真实选项）。
public struct SettingsPlaceholderView: View {
    public init() {}

    public var body: some View {
        VStack(spacing: 10) {
            Image(systemName: "gearshape")
                .font(.system(size: 28))
                .foregroundStyle(.secondary)
            Text("设置")
                .font(.headline)
            Text("偏好设置将在后续任务中接入")
                .font(.callout)
                .foregroundStyle(.secondary)
        }
        .frame(width: 420, height: 220)
        .padding()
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
