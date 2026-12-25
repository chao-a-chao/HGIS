import SwiftUI

/// 设置/关于页展示的可测试元信息与链接常量。
public struct SettingsInfo: Sendable {
    /// 应用名称。
    public static let appName = AppInfo.name
    /// 应用标语。
    public static let tagline = AppInfo.tagline
    /// 当前版本号（与 `AppInfo.version` 同源）。
    public static var version: String { AppInfo.version }
    /// 带「版本」前缀的展示文本。
    public static var versionText: String { "v\(version)" }

    /// 许可证名称。
    public static let licenseName = "PolyForm Noncommercial License 1.0.0"
    /// 许可证摘要：非商业免费，商业用途需授权。
    public static let licenseSummary = "社区版免费用于非商业目的（学习、研究、个人项目、教学、公益等）；商业用途须另行取得作者书面授权。"
    /// 商业授权提示。
    public static let commercialNotice = "将 HGIS 用于企业内部业务系统、SaaS、集成交付或其他商业场景前，请先阅读商业授权说明并联系作者。"

    /// 仓库根地址。
    public static let repositoryURL = URL(string: "https://github.com/chao-a-chao/HGIS")!
    /// 许可证全文。
    public static let licenseURL = URL(string: "https://github.com/chao-a-chao/HGIS/blob/main/LICENSE")!
    /// 贡献指南。
    public static let contributingURL = URL(string: "https://github.com/chao-a-chao/HGIS/blob/main/CONTRIBUTING.md")!
    /// 商业授权说明。
    public static let commercialLicenseURL = URL(string: "https://github.com/chao-a-chao/HGIS/blob/main/COMMERCIAL-LICENSE.md")!
    /// 赞助说明。
    public static let sponsorsURL = URL(string: "https://github.com/chao-a-chao/HGIS/blob/main/SPONSORS.md")!

    /// 项目链接条目。
    public struct LinkItem: Identifiable, Equatable, Sendable {
        public let id: String
        public let title: String
        public let systemImage: String
        public let url: URL

        public init(id: String, title: String, systemImage: String, url: URL) {
            self.id = id
            self.title = title
            self.systemImage = systemImage
            self.url = url
        }
    }

    /// 设置页展示的项目链接（仓库、贡献指南、商业授权、赞助说明）。
    public static let links: [LinkItem] = [
        LinkItem(
            id: "repository",
            title: "GitHub 仓库",
            systemImage: "chevron.left.forwardslash.chevron.right",
            url: repositoryURL
        ),
        LinkItem(
            id: "contributing",
            title: "贡献指南",
            systemImage: "hand.raised",
            url: contributingURL
        ),
        LinkItem(
            id: "commercial",
            title: "商业授权",
            systemImage: "building.2",
            url: commercialLicenseURL
        ),
        LinkItem(
            id: "sponsors",
            title: "赞助支持",
            systemImage: "heart",
            url: sponsorsURL
        ),
    ]
}

/// 设置窗口：应用版本、许可摘要与项目链接。
public struct SettingsView: View {
    private let columns = [
        GridItem(.flexible(), spacing: 8),
        GridItem(.flexible(), spacing: 8),
    ]

    public init() {}

    public var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            header

            GroupBox("许可证") {
                VStack(alignment: .leading, spacing: 6) {
                    Text(SettingsInfo.licenseName)
                        .font(.callout.weight(.medium))
                    Text(SettingsInfo.licenseSummary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Link(destination: SettingsInfo.licenseURL) {
                        Label("查看许可证全文", systemImage: "doc.text")
                    }
                    .font(.caption)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 2)
            }

            GroupBox("项目链接") {
                VStack(alignment: .leading, spacing: 8) {
                    LazyVGrid(columns: columns, alignment: .leading, spacing: 8) {
                        ForEach(SettingsInfo.links) { link in
                            Link(destination: link.url) {
                                Label(link.title, systemImage: link.systemImage)
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .font(.callout)
                            .help(link.url.absoluteString)
                        }
                    }
                    Text(SettingsInfo.commercialNotice)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 2)
            }
        }
        .padding(20)
        .frame(width: 460, height: 300, alignment: .topLeading)
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "globe.americas.fill")
                .font(.system(size: 22, weight: .medium))
                .foregroundStyle(.white)
                .frame(width: 44, height: 44)
                .background(
                    Color.accentColor,
                    in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                )
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Text(SettingsInfo.appName)
                        .font(.title3.weight(.semibold))
                    Text(SettingsInfo.versionText)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(.quaternary, in: Capsule())
                }
                Text(SettingsInfo.tagline)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            Spacer()
        }
    }
}
