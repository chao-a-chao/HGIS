import HGISKit
import SwiftUI

@main
struct HGISApp: App {
    var body: some Scene {
        WindowGroup("HGIS") {
            AppShellView()
                .frame(minWidth: 960, minHeight: 600)
        }
        .defaultSize(width: 1280, height: 800)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandGroup(after: .appInfo) {
                Button("关于 HGIS") {
                    AboutPanel.show()
                }
            }
        }

        Settings {
            SettingsPlaceholderView()
        }
    }
}
