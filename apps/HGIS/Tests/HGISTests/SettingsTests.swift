import Foundation
import Testing
@testable import HGISKit

@Suite("设置与关于")
struct SettingsTests {
    @Test("版本与应用元信息非空")
    func versionInfo() {
        #expect(SettingsInfo.appName == "HGIS")
        #expect(SettingsInfo.appName == AppInfo.name)
        #expect(!SettingsInfo.version.isEmpty)
        #expect(SettingsInfo.version == AppInfo.version)
        #expect(SettingsInfo.versionText == "v\(AppInfo.version)")
        #expect(!SettingsInfo.tagline.isEmpty)
        #expect(SettingsInfo.tagline == AppInfo.tagline)
    }

    @Test("许可摘要包含非商业与商业授权提示")
    func licenseInfo() {
        #expect(SettingsInfo.licenseName == "PolyForm Noncommercial License 1.0.0")
        #expect(SettingsInfo.licenseSummary.contains("非商业"))
        #expect(SettingsInfo.licenseSummary.contains("商业"))
        #expect(!SettingsInfo.commercialNotice.isEmpty)
        #expect(SettingsInfo.commercialNotice.contains("商业"))
    }

    @Test("仓库与文档链接指向正确路径")
    func repositoryLinks() {
        let repository = "https://github.com/chao-a-chao/HGIS"
        #expect(SettingsInfo.repositoryURL.absoluteString == repository)
        #expect(SettingsInfo.repositoryURL.scheme == "https")
        #expect(SettingsInfo.repositoryURL.host() == "github.com")
        #expect(SettingsInfo.repositoryURL.path() == "/chao-a-chao/HGIS")

        let expected: [(URL, String)] = [
            (SettingsInfo.licenseURL, "\(repository)/blob/main/LICENSE"),
            (SettingsInfo.contributingURL, "\(repository)/blob/main/CONTRIBUTING.md"),
            (SettingsInfo.commercialLicenseURL, "\(repository)/blob/main/COMMERCIAL-LICENSE.md"),
            (SettingsInfo.sponsorsURL, "\(repository)/blob/main/SPONSORS.md"),
        ]
        for (url, absolute) in expected {
            #expect(url.absoluteString == absolute)
            #expect(url.scheme == "https")
            #expect(url.host() == "github.com")
            #expect(url.path().hasPrefix("/chao-a-chao/HGIS/"))
        }
    }

    @Test("项目链接列表非空且不重复")
    func linkItems() {
        let links = SettingsInfo.links
        #expect(links.count == 4)
        #expect(links.allSatisfy { !$0.title.isEmpty })
        #expect(links.allSatisfy { !$0.systemImage.isEmpty })
        #expect(links.allSatisfy { $0.url.scheme == "https" })
        #expect(links.allSatisfy { $0.url.absoluteString.hasPrefix("https://github.com/chao-a-chao/HGIS") })
        #expect(Set(links.map(\.id)).count == links.count)
        #expect(Set(links.map(\.url)).count == links.count)

        let urls = Set(links.map(\.url))
        #expect(urls.contains(SettingsInfo.repositoryURL))
        #expect(urls.contains(SettingsInfo.contributingURL))
        #expect(urls.contains(SettingsInfo.commercialLicenseURL))
        #expect(urls.contains(SettingsInfo.sponsorsURL))
    }
}
