import AppKit
import SwiftUI

/// 符号缩略图形状（点/线/面）。
public enum TOCSymbolShape: String, Equatable, Sendable {
    case point
    case line
    case polygon
}

/// 符号颜色语义标记（跟随系统深浅色）。
public enum TOCColorToken: String, CaseIterable, Equatable, Sendable {
    case blue
    case green
    case red
    case orange
    case purple
    case teal
    case gray

    public var color: Color {
        switch self {
        case .blue: Color(nsColor: .systemBlue)
        case .green: Color(nsColor: .systemGreen)
        case .red: Color(nsColor: .systemRed)
        case .orange: Color(nsColor: .systemOrange)
        case .purple: Color(nsColor: .systemPurple)
        case .teal: Color(nsColor: .systemTeal)
        case .gray: Color(nsColor: .systemGray)
        }
    }
}

/// 从图层符号引用解析出的缩略图描述。
public struct TOCSymbol: Equatable, Sendable {
    public let shape: TOCSymbolShape
    public let color: TOCColorToken
    public let label: String

    public init(shape: TOCSymbolShape, color: TOCColorToken, label: String) {
        self.shape = shape
        self.color = color
        self.label = label
    }
}

/// 内容列表（TOC）纯逻辑：显示顺序（顶层在上）、拖拽索引换算、符号缩略解析。
public enum TOCModel {
    /// 引擎图层顺序为绘制顺序（索引 0 在最下层）；TOC 显示顺序与之相反（顶层在最上）。
    public static func displayLayers(_ layers: [EngineLayer]) -> [EngineLayer] {
        Array(layers.reversed())
    }

    /// 显示列表里的目标位置 → 引擎 `layer.reorder` 的目标索引（移除后插入语义）。
    public static func engineTargetIndex(displayDestination: Int, count: Int) -> Int? {
        guard count > 0, displayDestination >= 0, displayDestination < count else { return nil }
        return count - 1 - displayDestination
    }

    /// SwiftUI `onMove` 的插入偏移 → 移动完成后的最终显示索引。
    public static func finalDisplayIndex(from: Int, toOffset: Int, count: Int) -> Int? {
        guard count > 0, from >= 0, from < count, toOffset >= 0, toOffset <= count else { return nil }
        let proposed = toOffset > from ? toOffset - 1 : toOffset
        return min(max(proposed, 0), count - 1)
    }

    /// 指定图层在显示列表中的位置。
    public static func displayIndex(ofLayerID id: UInt64, in layers: [EngineLayer]) -> Int? {
        displayLayers(layers).firstIndex { $0.id == id }
    }

    /// 解析图层符号引用（如 `polygon:blue`、`line:red`、`point:green`）为缩略图形状与颜色。
    public static func symbol(for layer: EngineLayer) -> TOCSymbol {
        let raw = layer.symbol?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let lower = raw.lowercased()
        let shape: TOCSymbolShape
        if lower.contains("point") || lower.contains("点") || lower.contains("circle") {
            shape = .point
        } else if lower.contains("line") || lower.contains("线") {
            shape = .line
        } else if lower.contains("polygon") || lower.contains("面") || lower.contains("fill") {
            shape = .polygon
        } else {
            let ext = (layer.source as NSString?)?.pathExtension.lowercased() ?? ""
            switch ext {
            case "shp", "geojson", "json", "gpkg", "parquet":
                shape = .polygon
            case "csv", "txt":
                shape = .point
            default:
                shape = .polygon
            }
        }
        let color: TOCColorToken
        if lower.contains("green") || lower.contains("绿") {
            color = .green
        } else if lower.contains("red") || lower.contains("红") {
            color = .red
        } else if lower.contains("orange") || lower.contains("橙") {
            color = .orange
        } else if lower.contains("purple") || lower.contains("紫") {
            color = .purple
        } else if lower.contains("teal") || lower.contains("cyan") || lower.contains("青") {
            color = .teal
        } else if lower.contains("gray") || lower.contains("grey") || lower.contains("灰") {
            color = .gray
        } else {
            color = .blue
        }
        return TOCSymbol(shape: shape, color: color, label: raw.isEmpty ? "单一符号" : raw)
    }

    /// 组图层占位行文案（组模型待后续任务实现）。
    public static let groupPlaceholderTitle = "组图层"
    public static let groupPlaceholderDetail = "暂不支持图层组"
}

/// TOC 操作封装：所有变更走引擎命令总线，不在 UI 侧直接改状态。
@MainActor
public struct TOCActions {
    public let store: EngineStore

    public init(store: EngineStore) {
        self.store = store
    }

    public var displayLayers: [EngineLayer] {
        TOCModel.displayLayers(store.layers)
    }

    public func setVisibility(layerID: UInt64, visible: Bool) throws {
        try store.execute("layer.set_visibility", params: ["layer_id": layerID, "visible": visible])
    }

    public func toggleVisibility(_ layer: EngineLayer) throws {
        let current = store.layer(id: layer.id)?.visible ?? layer.visible
        try setVisibility(layerID: layer.id, visible: !current)
    }

    /// 把图层设为活动图层（保留该层已有选择）。
    public func selectLayer(_ layerID: UInt64) throws {
        let ids = store.selection.featureIDs(for: layerID)
        try store.execute("layer.select_features", params: ["layer_id": layerID, "feature_ids": ids])
    }

    /// 把图层移动到显示列表的最终位置（0 = 最顶层）。
    @discardableResult
    public func moveLayer(_ layerID: UInt64, toDisplayIndex target: Int) throws -> Bool {
        let count = store.layers.count
        guard let engineIndex = TOCModel.engineTargetIndex(displayDestination: target, count: count) else {
            return false
        }
        guard let current = TOCModel.displayIndex(ofLayerID: layerID, in: store.layers), current != target else {
            return false
        }
        try store.execute("layer.reorder", params: ["layer_id": layerID, "index": engineIndex])
        return true
    }

    /// 按显示顺序上移/下移 `delta` 个位置（负数为上移）。
    @discardableResult
    public func moveLayer(_ layerID: UInt64, byDisplayDelta delta: Int) throws -> Bool {
        guard let current = TOCModel.displayIndex(ofLayerID: layerID, in: store.layers) else { return false }
        return try moveLayer(layerID, toDisplayIndex: current + delta)
    }

    /// 处理 SwiftUI `onMove` 的偏移与目标，换算成引擎重排命令。
    @discardableResult
    public func handleMove(from offsets: IndexSet, toOffset destination: Int) throws -> Bool {
        let count = store.layers.count
        guard let source = offsets.first,
              let final = TOCModel.finalDisplayIndex(from: source, toOffset: destination, count: count),
              final != source else {
            return false
        }
        let display = displayLayers
        guard source < display.count else { return false }
        let layer = display[source]
        return try moveLayer(layer.id, toDisplayIndex: final)
    }

    /// 删除图层（已由调用方确认）。
    public func removeLayer(_ layerID: UInt64) async throws {
        _ = try await store.executeWithConfirmation("layer.remove", params: ["layer_id": layerID]) { _ in true }
    }
}

/// 内容列表（TOC）面板视图。
public struct TOCView: View {
    let store: EngineStore
    @State private var pendingRemoval: EngineLayer?
    @State private var errorText: String?

    public init(store: EngineStore) {
        self.store = store
    }

    public var body: some View {
        let actions = TOCActions(store: store)
        let display = actions.displayLayers
        VStack(spacing: 0) {
            if display.isEmpty {
                emptyState
            } else {
                List {
                    Section {
                        ForEach(display) { layer in
                            TOCLayerRow(
                                layer: layer,
                                symbol: TOCModel.symbol(for: layer),
                                isActive: store.selection.activeLayer == layer.id,
                                selectedCount: store.selection.featureIDs(for: layer.id).count,
                                canMoveUp: (TOCModel.displayIndex(ofLayerID: layer.id, in: store.layers) ?? 0) > 0,
                                canMoveDown: (TOCModel.displayIndex(ofLayerID: layer.id, in: store.layers) ?? 0) < display.count - 1,
                                onToggleVisibility: { perform { try actions.toggleVisibility(layer) } },
                                onSelect: { perform { try actions.selectLayer(layer.id) } },
                                onMoveUp: { perform { try actions.moveLayer(layer.id, byDisplayDelta: -1) } },
                                onMoveDown: { perform { try actions.moveLayer(layer.id, byDisplayDelta: 1) } },
                                onDelete: { pendingRemoval = layer }
                            )
                        }
                        .onMove { offsets, destination in
                            perform { _ = try actions.handleMove(from: offsets, toOffset: destination) }
                        }
                    } header: {
                        HStack {
                            Text("图层（顶层在上）")
                            Spacer()
                            Text("\(display.count)")
                                .monospacedDigit()
                                .foregroundStyle(.tertiary)
                        }
                    }
                    Section {
                        HStack(spacing: 8) {
                            Image(systemName: "folder")
                                .foregroundStyle(.tertiary)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(TOCModel.groupPlaceholderTitle)
                                    .foregroundStyle(.secondary)
                                Text(TOCModel.groupPlaceholderDetail)
                                    .font(.caption2)
                                    .foregroundStyle(.tertiary)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityElement(children: .combine)
                        .accessibilityLabel("组图层占位，暂不支持图层组")
                    }
                }
                .listStyle(.sidebar)
                .environment(\.defaultMinListRowHeight, 26)
            }
            if let errorText {
                Text(errorText)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
            }
        }
        .alert("删除图层", isPresented: removalBinding, presenting: pendingRemoval) { layer in
            Button("删除", role: .destructive) {
                Task { @MainActor in
                    do {
                        try await actions.removeLayer(layer.id)
                        pendingRemoval = nil
                    } catch {
                        errorText = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
                        pendingRemoval = nil
                    }
                }
            }
            Button("取消", role: .cancel) {
                pendingRemoval = nil
            }
        } message: { layer in
            Text("将删除图层「\(layer.name)」及其选择集，可使用撤销恢复。")
        }
    }

    private var emptyState: some View {
        VStack(spacing: 8) {
            Image(systemName: "square.3.layers.3d")
                .font(.system(size: 26))
                .foregroundStyle(.tertiary)
            Text("尚无图层")
                .font(.callout.weight(.medium))
                .foregroundStyle(.secondary)
            Text("打开数据后可在此管理图层顺序与可见性")
                .font(.caption)
                .foregroundStyle(.tertiary)
                .multilineTextAlignment(.center)
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var removalBinding: Binding<Bool> {
        Binding(
            get: { pendingRemoval != nil },
            set: { if !$0 { pendingRemoval = nil } }
        )
    }

    private func perform(_ action: () throws -> Void) {
        do {
            try action()
            errorText = nil
        } catch {
            errorText = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
        }
    }
}

/// 单行图层条目：可见性、符号缩略、名称/来源、选择徽标与右键菜单。
struct TOCLayerRow: View {
    let layer: EngineLayer
    let symbol: TOCSymbol
    let isActive: Bool
    let selectedCount: Int
    let canMoveUp: Bool
    let canMoveDown: Bool
    let onToggleVisibility: () -> Void
    let onSelect: () -> Void
    let onMoveUp: () -> Void
    let onMoveDown: () -> Void
    let onDelete: () -> Void

    var body: some View {
        HStack(spacing: 7) {
            Button(action: onToggleVisibility) {
                Image(systemName: layer.visible ? "eye" : "eye.slash")
                    .font(.system(size: 11))
                    .foregroundStyle(layer.visible ? .secondary : .tertiary)
                    .frame(width: 18, height: 18)
            }
            .buttonStyle(.borderless)
            .help(layer.visible ? "隐藏图层" : "显示图层")
            .accessibilityLabel(layer.visible ? "隐藏图层 \(layer.name)" : "显示图层 \(layer.name)")

            TOCSymbolThumbnail(symbol: symbol)

            VStack(alignment: .leading, spacing: 1) {
                Text(layer.name)
                    .font(.system(size: 12.5, weight: isActive ? .semibold : .regular))
                    .foregroundStyle(layer.visible ? .primary : .secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                if let source = layer.source, !source.isEmpty {
                    Text(source)
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            Spacer(minLength: 4)
            if selectedCount > 0 {
                Text("\(selectedCount)")
                    .font(.caption2.monospacedDigit())
                    .padding(.horizontal, 5)
                    .padding(.vertical, 1)
                    .background(Color.accentColor.opacity(0.22), in: Capsule())
                    .help("该图层已选中 \(selectedCount) 个要素")
            }
        }
        .padding(.vertical, 2)
        .padding(.horizontal, 4)
        .background(
            RoundedRectangle(cornerRadius: 5)
                .fill(isActive ? Color.accentColor.opacity(0.14) : Color.clear)
        )
        .contentShape(Rectangle())
        .onTapGesture(perform: onSelect)
        .contextMenu {
            Button(layer.visible ? "隐藏图层" : "显示图层", action: onToggleVisibility)
            Divider()
            Button("上移一层", action: onMoveUp)
                .disabled(!canMoveUp)
            Button("下移一层", action: onMoveDown)
                .disabled(!canMoveDown)
            Divider()
            Button("缩放至图层") {}
                .disabled(true)
            Button("打开属性表") {}
                .disabled(true)
            Divider()
            Button("删除图层", role: .destructive, action: onDelete)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("图层 \(layer.name)，\(layer.visible ? "可见" : "隐藏")，符号 \(symbol.label)")
        .accessibilityAddTraits(isActive ? [.isSelected] : [])
    }
}

/// 符号缩略图（点/线/面 + 颜色），Canvas 绘制，适配深浅色。
public struct TOCSymbolThumbnail: View {
    public let symbol: TOCSymbol

    public init(symbol: TOCSymbol) {
        self.symbol = symbol
    }

    public var body: some View {
        Canvas { context, size in
            let rect = CGRect(origin: .zero, size: size).insetBy(dx: 2, dy: 2)
            switch symbol.shape {
            case .point:
                let radius = min(rect.width, rect.height) * 0.34
                let circle = CGRect(
                    x: size.width / 2 - radius,
                    y: size.height / 2 - radius,
                    width: radius * 2,
                    height: radius * 2
                )
                context.fill(Path(ellipseIn: circle), with: .color(symbol.color.color))
            case .line:
                var path = Path()
                path.move(to: CGPoint(x: rect.minX, y: rect.maxY))
                path.addLine(to: CGPoint(x: rect.midX, y: rect.minY + rect.height * 0.15))
                path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY - rect.height * 0.25))
                context.stroke(
                    path,
                    with: .color(symbol.color.color),
                    style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round)
                )
            case .polygon:
                let path = Path(roundedRect: rect, cornerRadius: 3)
                context.fill(path, with: .color(symbol.color.color.opacity(0.65)))
                context.stroke(path, with: .color(symbol.color.color), lineWidth: 1.5)
            }
        }
        .frame(width: 18, height: 18)
        .accessibilityHidden(true)
    }
}