import Foundation
import Testing
@testable import HGISKit

@MainActor
@Suite("停靠系统与外观")
struct DockSystemTests {
    private func makeDefaults() -> (UserDefaults, String) {
        let name = "hgis.tests.dock." + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return (defaults, name)
    }

    @Test("默认停靠布局：内容列表/目录/工具箱在左，属性表在右")
    func defaultLayout() {
        let (defaults, name) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: name) }
        let dock = DockLayout(defaults: defaults)
        #expect(dock.position(of: .toc) == .left)
        #expect(dock.position(of: .catalog) == .left)
        #expect(dock.position(of: .toolbox) == .left)
        #expect(dock.position(of: .table) == .right)
        #expect(dock.panels(in: .left) == [.toc, .catalog, .toolbox])
        #expect(dock.panels(in: .right) == [.table])
        #expect(dock.panels(in: .hidden).isEmpty)
        #expect(dock.hasVisiblePanels(in: .left))
        #expect(dock.hasVisiblePanels(in: .right))
        #expect(!dock.hasVisiblePanels(in: .hidden))
        #expect(DockPanel.allCases.count == 4)
        #expect(!DockPanel.allCases.contains { $0 == .catalog && $0.title.isEmpty })
    }

    @Test("拖拽停靠：移动面板到目标列并忽略非法载荷")
    func dragAndDrop() {
        let (defaults, name) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: name) }
        let dock = DockLayout(defaults: defaults)
        #expect(dock.drop(identifier: DockPanel.table.rawValue, to: .left))
        #expect(dock.position(of: .table) == .left)
        #expect(dock.panels(in: .left) == [.toc, .catalog, .toolbox, .table])
        #expect(!dock.hasVisiblePanels(in: .right))
        // 重复放到同一列不产生变化
        #expect(!dock.drop(identifier: DockPanel.table.rawValue, to: .left))
        // 非法载荷被拒绝
        #expect(!dock.drop(identifier: "unknown", to: .right))
        // 放回右侧
        #expect(dock.drop(identifier: DockPanel.catalog.rawValue, to: .right))
        #expect(dock.panels(in: .right) == [.catalog])
        #expect(dock.move(.catalog, to: .right) == false)
        #expect(dock.isVisible(.catalog))
    }

    @Test("显隐切换保留最近停靠侧，折叠与恢复整列")
    func toggleHideRestore() {
        let (defaults, name) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: name) }
        let dock = DockLayout(defaults: defaults)
        // 隐藏属性表（右侧），再显示应回到右侧
        #expect(dock.toggle(.table))
        #expect(dock.position(of: .table) == .hidden)
        #expect(!dock.isVisible(.table))
        #expect(dock.toggle(.table))
        #expect(dock.position(of: .table) == .right)
        // 隐藏左侧整列
        dock.hide(.left)
        #expect(!dock.hasVisiblePanels(in: .left))
        #expect(dock.panels(in: .hidden) == [.toc, .catalog, .toolbox])
        // 恢复左侧列
        dock.restore(.left)
        #expect(dock.panels(in: .left) == [.toc, .catalog, .toolbox])
        #expect(dock.position(of: .table) == .right)
        // 隐藏后切换到另一侧再隐藏，恢复时回到新的最近侧
        #expect(dock.move(.catalog, to: .right))
        #expect(dock.toggle(.catalog))
        #expect(dock.position(of: .catalog) == .hidden)
        #expect(dock.toggle(.catalog))
        #expect(dock.position(of: .catalog) == .right)
    }

    @Test("重置恢复默认布局且持久化可重载")
    func persistenceAndReset() {
        let (defaults, name) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: name) }
        let dock = DockLayout(defaults: defaults)
        #expect(dock.drop(identifier: DockPanel.table.rawValue, to: .left))
        dock.hide(.left)
        // 重新加载应还原持久化状态
        let reloaded = DockLayout(defaults: defaults)
        #expect(reloaded.position(of: .table) == .hidden)
        #expect(reloaded.position(of: .catalog) == .hidden)
        #expect(reloaded.position(of: .toolbox) == .hidden)
        // 重置
        reloaded.reset()
        #expect(reloaded.position(of: .catalog) == .left)
        #expect(reloaded.position(of: .toolbox) == .left)
        #expect(reloaded.position(of: .table) == .right)
        let afterReset = DockLayout(defaults: defaults)
        #expect(afterReset.position(of: .table) == .right)
        // 损坏值回退默认
        defaults.set("bogus", forKey: "hgis.dock.table")
        let fallback = DockLayout(defaults: defaults)
        #expect(fallback.position(of: .table) == .right)
    }

    @Test("外观模式：默认跟随系统、切换持久化、提供语义映射")
    func appearanceStore() {
        let (defaults, name) = makeDefaults()
        defer { defaults.removePersistentDomain(forName: name) }
        let store = AppearanceStore(defaults: defaults, key: "hgis.tests.appearance")
        #expect(store.selection == .system)
        #expect(store.selection.colorScheme == nil)
        store.selection = .dark
        #expect(store.selection.colorScheme == .dark)
        #expect(store.selection.nsAppearance?.name == .darkAqua)
        let reloaded = AppearanceStore(defaults: defaults, key: "hgis.tests.appearance")
        #expect(reloaded.selection == .dark)
        let light = AppAppearance.light
        #expect(light.title == "浅色")
        #expect(light.colorScheme == .light)
        #expect(light.nsAppearance?.name == .aqua)
        #expect(AppAppearance.allCases.map(\.title) == ["跟随系统", "浅色", "深色"])
        #expect(AppAppearance.allCases.allSatisfy { !$0.systemImage.isEmpty })
        // 非法持久化值回退跟随系统
        defaults.set("neon", forKey: "hgis.tests.appearance")
        let fallback = AppearanceStore(defaults: defaults, key: "hgis.tests.appearance")
        #expect(fallback.selection == .system)
    }

    @Test("停靠位置与面板的标识、标题、图标和兼容映射完整")
    func dockMetadata() {
        #expect(DockPosition.allCases == [.left, .right, .hidden])
        #expect(DockPosition.left.isVisibleColumn)
        #expect(DockPosition.right.isVisibleColumn)
        #expect(!DockPosition.hidden.isVisibleColumn)
        #expect(DockPosition.allCases.allSatisfy { !$0.title.isEmpty && !$0.systemImage.isEmpty })
        for panel in DockPanel.allCases {
            #expect(panel.id == panel.rawValue)
            #expect(!panel.title.isEmpty)
            #expect(!panel.systemImage.isEmpty)
            #expect(!panel.placeholder.isEmpty)
            #expect(DockPanel(dragIdentifier: panel.rawValue) == panel)
            if let item = panel.sidebarItem {
                #expect(item.title == panel.title)
                #expect(item.systemImage == panel.systemImage)
            } else {
                #expect(panel == .toc)
            }
        }
        #expect(DockPanel(dragIdentifier: "map") == nil)
    }
}