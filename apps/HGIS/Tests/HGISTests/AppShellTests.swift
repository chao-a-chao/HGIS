import Testing
@testable import HGISKit

@Suite("应用壳")
struct AppShellTests {
    @Test("侧边栏入口完整")
    func sidebarItems() {
        #expect(SidebarItem.allCases.count == 4)
        #expect(SidebarItem.map.title == "地图")
        #expect(SidebarItem.allCases.allSatisfy { !$0.systemImage.isEmpty })
    }

    @Test("应用元信息")
    func appInfo() {
        #expect(AppInfo.name == "HGIS")
        #expect(!AppInfo.version.isEmpty)
    }
}
