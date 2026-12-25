import AppKit
import HGISKit
import SwiftUI

@main
struct HGISApp: App {
    @StateObject private var appearance = AppearanceStore()

    var body: some Scene {
        WindowGroup("HGIS", id: "main") {
            AppShellView(appearance: appearance)
                .frame(minWidth: 960, minHeight: 600)
        }
        .defaultSize(width: 1280, height: 800)
        .commands {
            HGISCommands(appearance: appearance)
        }

        Settings {
            SettingsView()
        }
    }
}

/// 应用菜单栏命令：新建窗口、面板停靠、外观、全屏与关于。
struct HGISCommands: Commands {
    @ObservedObject var appearance: AppearanceStore
    @FocusedValue(\.dockLayout) private var dock
    @FocusedValue(\.mapInteraction) private var mapInteraction
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("新建窗口") {
                openWindow(id: "main")
            }
            .keyboardShortcut("n", modifiers: .command)
        }

        CommandGroup(after: .appInfo) {
            Button("关于 HGIS") {
                AboutPanel.show()
            }
            Divider()
            Menu("外观") {
                ForEach(AppAppearance.allCases) { mode in
                    Button {
                        appearance.selection = mode
                    } label: {
                        if appearance.selection == mode {
                            Label(mode.title, systemImage: "checkmark")
                        } else {
                            Text(mode.title)
                        }
                    }
                }
            }
        }

        CommandGroup(after: .toolbar) {
            Button("折叠/展开左侧面板") {
                toggleColumn(.left)
            }
            .keyboardShortcut("s", modifiers: [.control, .command])
            .disabled(dock == nil)
            Button("折叠/展开右侧面板") {
                toggleColumn(.right)
            }
            .disabled(dock == nil)
            Divider()
            Button("重置面板布局") {
                dock?.reset()
            }
            .disabled(dock == nil)
        }

        CommandMenu("面板") {
            ForEach(DockPanel.allCases) { panel in
                Button {
                    dock?.toggle(panel)
                } label: {
                    if let dock, dock.isVisible(panel) {
                        Label("隐藏\(panel.title)", systemImage: "checkmark")
                    } else {
                        Text("显示\(panel.title)")
                    }
                }
                .disabled(dock == nil)
            }
            Divider()
            Button("恢复全部面板") {
                dock?.restore(.left)
                dock?.restore(.right)
            }
            .disabled(dock == nil)
        }

        CommandMenu("视图") {
            Button("放大") {
                mapInteraction?.zoom(by: 1.25)
            }
            .keyboardShortcut("=", modifiers: .command)
            .disabled(mapInteraction == nil)
            Button("缩小") {
                mapInteraction?.zoom(by: 0.8)
            }
            .keyboardShortcut("-", modifiers: .command)
            .disabled(mapInteraction == nil)
            Button("重置视图") {
                mapInteraction?.resetView()
            }
            .keyboardShortcut("0", modifiers: .command)
            .disabled(mapInteraction == nil)
            Button("重置旋转") {
                mapInteraction?.resetRotation()
            }
            .keyboardShortcut("r", modifiers: [.command, .option])
            .disabled(mapInteraction == nil)
            Divider()
            Button("切换全屏") {
                NSApp.keyWindow?.toggleFullScreen(nil)
            }
            .keyboardShortcut("f", modifiers: [.control, .command])
            Divider()
            ForEach(AppAppearance.allCases) { mode in
                Button {
                    appearance.selection = mode
                } label: {
                    if appearance.selection == mode {
                        Label(mode.title, systemImage: "checkmark")
                    } else {
                        Text(mode.title)
                    }
                }
            }
        }
    }

    private func toggleColumn(_ position: DockPosition) {
        guard let dock else { return }
        if dock.hasVisiblePanels(in: position) {
            dock.hide(position)
        } else {
            dock.restore(position)
        }
    }
}