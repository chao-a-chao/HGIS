import AppKit
import Combine
import Foundation
import Observation
import SwiftUI
import UniformTypeIdentifiers

/// 打开数据文件时识别出的文件类别（按扩展名小写匹配）。
public enum DataFileKind: String, CaseIterable, Sendable {
    case shapefile
    case geopackage
    case geojson
    case geotiff
    case project
    case unsupported

    /// 引擎当前支持的数据文件扩展名（含点，供菜单/错误提示）。
    public static let supportedDataExtensions: [String] = [
        ".shp", ".gpkg", ".geojson", ".json", ".ndjson", ".tif", ".tiff",
    ]

    /// 选择面板允许的扩展名（含项目文件，选中后给出可读提示）。
    public static let openPanelExtensions: [String] = supportedDataExtensions + [".hgisproj"]

    /// 由 URL 的扩展名识别类别（忽略大小写；无扩展名视为不支持）。
    public static func detect(_ url: URL) -> DataFileKind {
        switch url.pathExtension.lowercased() {
        case "shp": .shapefile
        case "gpkg": .geopackage
        case "geojson", "json", "ndjson": .geojson
        case "tif", "tiff": .geotiff
        case "hgisproj": .project
        default: .unsupported
        }
    }

    /// 是否为引擎当前可直接打开的数据文件。
    public var isDataFile: Bool {
        switch self {
        case .shapefile, .geopackage, .geojson, .geotiff: true
        case .project, .unsupported: false
        }
    }

    /// 类别中文说明。
    public var title: String {
        switch self {
        case .shapefile: "Shapefile"
        case .geopackage: "GeoPackage"
        case .geojson: "GeoJSON"
        case .geotiff: "GeoTIFF"
        case .project: "HGIS 工程"
        case .unsupported: "不支持的文件"
        }
    }

    /// 面板允许的内容类型（基于扩展名动态生成，无法识别的扩展名回退到 `.data`）。
    public static var allowedContentTypes: [UTType] {
        var result: [UTType] = []
        var seen = Set<String>()
        for ext in openPanelExtensions {
            let type = UTType(filenameExtension: ext) ?? .data
            if seen.insert(type.identifier).inserted {
                result.append(type)
            }
        }
        return result.isEmpty ? [.data] : result
    }
}

/// 打开结果中的范围（map units）。
public struct OpenedExtent: Equatable, Hashable, Sendable, Codable {
    public let minX: Double
    public let minY: Double
    public let maxX: Double
    public let maxY: Double

    public init(minX: Double, minY: Double, maxX: Double, maxY: Double) {
        self.minX = minX
        self.minY = minY
        self.maxX = maxX
        self.maxY = maxY
    }
}

/// 打开结果中的单个图层摘要（来源 `layer.open_file` 返回 JSON）。
public struct OpenedFileLayer: Equatable, Sendable, Codable {
    public let layerId: UInt64
    public let name: String
    public let source: String?
    public let kind: String
    public let geometry: String
    public let featureCount: UInt64?
    public let crs: String?
    public let extent: OpenedExtent?
    public let warnings: [String]

    public init(
        layerId: UInt64,
        name: String,
        source: String? = nil,
        kind: String = "vector",
        geometry: String = "point",
        featureCount: UInt64? = nil,
        crs: String? = nil,
        extent: OpenedExtent? = nil,
        warnings: [String] = []
    ) {
        self.layerId = layerId
        self.name = name
        self.source = source
        self.kind = kind
        self.geometry = geometry
        self.featureCount = featureCount
        self.crs = crs
        self.extent = extent
        self.warnings = warnings
    }
}



/// `layer.open_file` 命令结果：打开的数据源、追加的图层与当前工程 CRS。
public struct OpenFileResult: Equatable, Sendable, Decodable {
    public let path: String
    public let layers: [OpenedFileLayer]
    public let crs: String?

    enum CodingKeys: String, CodingKey {
        case path, layers, crs
    }

    public init(path: String, layers: [OpenedFileLayer], crs: String? = nil) {
        self.path = path
        self.layers = layers
        self.crs = crs
    }

    /// 解析引擎返回值（`layer.open_file` 的 snake_case JSON）。
    public init(json: String) throws {
        guard let data = json.data(using: .utf8) else {
            throw FileOpenError.invalidResult("返回值不是有效的 UTF-8 文本")
        }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        do {
            self = try decoder.decode(OpenFileResult.self, from: data)
        } catch {
            throw FileOpenError.invalidResult(error.localizedDescription)
        }
    }
}

/// 打开文件流程中的 Swift 侧错误（引擎错误使用 `EngineError`）。
public enum FileOpenError: Error, LocalizedError, Equatable, Sendable {
    /// 引擎尚未初始化完成。
    case engineUnavailable
    /// 引擎返回结果无法解析。
    case invalidResult(String)

    public var errorDescription: String? {
        switch self {
        case .engineUnavailable:
            "引擎尚未就绪，暂时无法打开数据文件"
        case .invalidResult(let message):
            "无法解析打开结果：\(message)"
        }
    }
}

/// 最近打开文件记录（UserDefaults 持久化，最多 10 条，最新在前，按路径去重）。
@MainActor
public final class RecentFilesStore: ObservableObject {
    /// 共享实例（应用运行时使用）。
    public static let shared = RecentFilesStore()

    /// 最近打开的文件路径（标准化的绝对路径，最新在前）。
    @Published public private(set) var paths: [String]

    private let defaults: UserDefaults?
    private let key: String
    private let limit: Int

    public init(
        defaults: UserDefaults? = .standard,
        key: String = "hgis.recentFiles",
        limit: Int = 10
    ) {
        self.defaults = defaults
        self.key = key
        self.limit = max(1, limit)
        let stored = defaults?.stringArray(forKey: key) ?? []
        var seen = Set<String>()
        var cleaned: [String] = []
        for raw in stored {
            let path = Self.normalize(raw)
            if !path.isEmpty, seen.insert(path).inserted {
                cleaned.append(path)
            }
        }
        self.paths = Array(cleaned.prefix(self.limit))
    }

    /// 添加到最前（已存在则移到最前），并裁剪到上限。
    public func add(_ path: String) {
        let normalized = Self.normalize(path)
        guard !normalized.isEmpty else { return }
        var next = paths.filter { $0 != normalized }
        next.insert(normalized, at: 0)
        paths = Array(next.prefix(limit))
        persist()
    }

    /// 移除单条记录（文件缺失时可清理）。
    public func remove(_ path: String) {
        let normalized = Self.normalize(path)
        let next = paths.filter { $0 != normalized }
        guard next != paths else { return }
        paths = next
        persist()
    }

    /// 清空全部记录。
    public func removeAll() {
        guard !paths.isEmpty else { return }
        paths = []
        persist()
    }

    private func persist() {
        defaults?.set(paths, forKey: key)
    }

    /// 路径规范化：去空白、标准化（解析 `..` 与重复分隔符）；空串返回空串。
    public static func normalize(_ path: String) -> String {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        return URL(fileURLWithPath: trimmed).standardizedFileURL.path
    }
}

/// 打开数据文件控制器：面板选择、命令调用、最近打开记录与可读错误提示。
@MainActor
@Observable
public final class FileOpenController {
    /// 可读错误信息（`nil` 表示无错误）。
    public var errorMessage: String?
    /// 最近一次成功打开的解析结果（可能包含多个图层）。
    public private(set) var lastResults: [OpenFileResult] = []

    @ObservationIgnored private let store: EngineStore?
    @ObservationIgnored public let recents: RecentFilesStore

    public init(store: EngineStore?, recents: RecentFilesStore = .shared) {
        self.store = store
        self.recents = recents
    }

    /// 弹出系统文件选择面板，选择后逐个打开。
    public func openPanel() {
        let panel = NSOpenPanel()
        panel.title = "打开数据"
        panel.message = "选择要打开的数据文件（SHP、GeoPackage、GeoJSON、GeoTIFF）"
        panel.prompt = "打开"
        panel.allowsMultipleSelection = true
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.allowedContentTypes = DataFileKind.allowedContentTypes
        guard panel.runModal() == .OK else { return }
        open(urls: panel.urls)
    }

    /// 打开单个文件；成功返回结果，失败记录可读错误并返回 `nil`。
    @discardableResult
    public func open(url: URL) -> OpenFileResult? {
        open(urls: [url]).first
    }

    /// 打开多个文件（按选择顺序逐个打开；失败项汇总为可读错误，不中断其他文件）。
    @discardableResult
    public func open(urls: [URL]) -> [OpenFileResult] {
        var results: [OpenFileResult] = []
        var errors: [String] = []
        for url in urls {
            do {
                let result = try performOpen(url: url)
                results.append(result)
            } catch {
                errors.append("\(url.lastPathComponent)：\(Self.describe(error))")
            }
        }
        if results.isEmpty {
            lastResults = []
        } else {
            lastResults = results
        }
        errorMessage = errors.isEmpty ? nil : errors.joined(separator: "\n")
        return results
    }

    /// 从最近打开记录中打开指定路径。
    public func openRecent(_ path: String) {
        open(urls: [URL(fileURLWithPath: path)])
    }

    /// 清除当前错误提示。
    public func clearError() {
        errorMessage = nil
    }

    /// 最近打开菜单的条目标题：文件名 + 所在文件夹（便于区分同名文件）。
    public static func recentMenuTitle(for path: String) -> String {
        let url = URL(fileURLWithPath: path)
        let name = url.lastPathComponent
        let parent = url.deletingLastPathComponent().lastPathComponent
        return parent.isEmpty ? name : "\(name) — \(parent)"
    }

    private func performOpen(url: URL) throws -> OpenFileResult {
        guard let store else {
            throw FileOpenError.engineUnavailable
        }
        let result = try store.execute("layer.open_file", params: ["path": url.path])
        store.flushPendingEvents()
        guard let json = result.valueJSON else {
            throw FileOpenError.invalidResult("引擎未返回打开结果")
        }
        let parsed = try OpenFileResult(json: json)
        recents.add(parsed.path)
        return parsed
    }

    static func describe(_ error: Error) -> String {
        if let localized = error as? LocalizedError, let description = localized.errorDescription {
            return description
        }
        return error.localizedDescription
    }
}

/// 应用级文件打开路由：把 Finder / Dock 的「打开文件」请求交给当前窗口的控制器。
///
/// 控制器注册前到达的请求先暂存，注册后立即补发；对短时间内重复投递的同一批 URL 去重。
@MainActor
public final class FileOpenRouter {
    public static let shared = FileOpenRouter()

    private var handler: (([URL]) -> Void)?
    private var pending: [URL] = []
    private var lastRoute: (urls: [URL], time: Date)?

    public init() {}

    /// 注册处理回调（窗口出现时调用）；成功后立即处理暂存请求。
    public func register(_ handler: @escaping ([URL]) -> Void) {
        self.handler = handler
        let queued = pending
        pending.removeAll()
        if !queued.isEmpty {
            handler(queued)
        }
    }

    /// 投递待打开的文件 URL（仅接受本地文件 URL）。
    public func route(_ urls: [URL]) {
        let files = urls.filter { $0.isFileURL }
        guard !files.isEmpty else { return }
        let now = Date()
        if let lastRoute, lastRoute.urls == files, now.timeIntervalSince(lastRoute.time) < 1.0 {
            return
        }
        lastRoute = (files, now)
        if let handler {
            handler(files)
        } else {
            pending.append(contentsOf: files)
        }
    }

    /// 重置状态（测试隔离用）。
    public func reset() {
        handler = nil
        pending.removeAll()
        lastRoute = nil
    }
}

/// 菜单命令与工具栏通过聚焦场景值访问当前窗口的打开控制器。
private struct FileOpenFocusedKey: FocusedValueKey {
    typealias Value = FileOpenController
}

extension FocusedValues {
    public var fileOpen: FileOpenController? {
        get { self[FileOpenFocusedKey.self] }
        set { self[FileOpenFocusedKey.self] = newValue }
    }
}
