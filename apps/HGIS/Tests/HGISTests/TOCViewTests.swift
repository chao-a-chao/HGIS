import Foundation
import Testing
@testable import HGISKit

@MainActor
@Suite("内容列表 TOC")
struct TOCViewTests {
    private func layer(id: UInt64, name: String, source: String? = nil, symbol: String? = nil, visible: Bool = true) -> EngineLayer {
        EngineLayer(id: id, name: name, source: source, symbol: symbol, visible: visible)
    }

    @Test("显示顺序与引擎绘制顺序相反，索引换算与 onMove 归一化正确")
    func orderMapping() {
        let layers = [
            layer(id: 1, name: "底层"),
            layer(id: 2, name: "中层"),
            layer(id: 3, name: "顶层"),
        ]
        let display = TOCModel.displayLayers(layers)
        #expect(display.map(\.id) == [3, 2, 1])
        #expect(TOCModel.displayIndex(ofLayerID: 1, in: layers) == 2)
        #expect(TOCModel.displayIndex(ofLayerID: 99, in: layers) == nil)
        #expect(TOCModel.engineTargetIndex(displayDestination: 0, count: 3) == 2)
        #expect(TOCModel.engineTargetIndex(displayDestination: 2, count: 3) == 0)
        #expect(TOCModel.engineTargetIndex(displayDestination: 3, count: 3) == nil)
        #expect(TOCModel.engineTargetIndex(displayDestination: -1, count: 3) == nil)
        #expect(TOCModel.engineTargetIndex(displayDestination: 0, count: 0) == nil)
        // onMove 插入偏移 → 最终索引
        #expect(TOCModel.finalDisplayIndex(from: 0, toOffset: 3, count: 3) == 2)
        #expect(TOCModel.finalDisplayIndex(from: 2, toOffset: 0, count: 3) == 0)
        #expect(TOCModel.finalDisplayIndex(from: 1, toOffset: 2, count: 3) == 1)
        #expect(TOCModel.finalDisplayIndex(from: 1, toOffset: 1, count: 3) == 1)
        #expect(TOCModel.finalDisplayIndex(from: 3, toOffset: 0, count: 3) == nil)
        #expect(TOCModel.finalDisplayIndex(from: 0, toOffset: 4, count: 3) == nil)
        #expect(TOCModel.finalDisplayIndex(from: 0, toOffset: 0, count: 0) == nil)
    }

    @Test("符号缩略解析：形状、颜色、中文与扩展名回退")
    func symbolResolution() {
        let cases: [(String?, String?, TOCSymbolShape, TOCColorToken, String)] = [
            ("polygon:blue", nil, .polygon, .blue, "polygon:blue"),
            ("line:red", nil, .line, .red, "line:red"),
            ("point:green", nil, .point, .green, "point:green"),
            ("面:橙", nil, .polygon, .orange, "面:橙"),
            ("线:紫", nil, .line, .purple, "线:紫"),
            ("点:青", nil, .point, .teal, "点:青"),
            ("fill:gray", nil, .polygon, .gray, "fill:gray"),
            (nil, "/data/roads.shp", .polygon, .blue, "单一符号"),
            (nil, "/data/points.csv", .point, .blue, "单一符号"),
            (nil, nil, .polygon, .blue, "单一符号"),
            ("  ", "/data/x.gpkg", .polygon, .blue, "单一符号"),
            ("circle", nil, .point, .blue, "circle"),
            ("unknown", "/data/x.tif", .polygon, .blue, "unknown"),
        ]
        for (symbol, source, shape, color, label) in cases {
            let parsed = TOCModel.symbol(for: layer(id: 1, name: "L", source: source, symbol: symbol))
            #expect(parsed.shape == shape, "symbol=\(symbol ?? "nil") source=\(source ?? "nil")")
            #expect(parsed.color == color, "symbol=\(symbol ?? "nil")")
            #expect(parsed.label == label)
        }
        #expect(TOCColorToken.allCases.allSatisfy { $0.rawValue == $0.rawValue.lowercased() })
        #expect(TOCModel.groupPlaceholderTitle == "组图层")
        #expect(!TOCModel.groupPlaceholderDetail.isEmpty)
    }

    @Test("TOC 操作走命令总线：可见性、选择、重排与删除")
    func actionsDriveEngineCommands() async throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "A"])
        try store.execute("layer.add", params: ["name": "B"])
        try store.execute("layer.add", params: ["name": "C"])
        let actions = TOCActions(store: store)
        #expect(actions.displayLayers.map(\.name) == ["C", "B", "A"])

        // 可见性切换
        let b = actions.displayLayers[1]
        try actions.toggleVisibility(b)
        #expect(store.layer(id: b.id)?.visible == false)
        try actions.toggleVisibility(b)
        #expect(store.layer(id: b.id)?.visible == true)
        try actions.setVisibility(layerID: b.id, visible: false)
        #expect(store.layer(id: b.id)?.visible == false)

        // 选择图层：活动图层更新，原选择清空
        try actions.selectLayer(b.id)
        #expect(store.selection.activeLayer == b.id)
        #expect(store.selection.featureCount == 0)

        // 拖拽：把顶层 C 拖到底部（onMove 0 → 3）
        let moved = try actions.handleMove(from: IndexSet(integer: 0), toOffset: 3)
        #expect(moved)
        #expect(store.layers.map(\.name) == ["C", "A", "B"], "引擎顺序底层在上")
        #expect(actions.displayLayers.map(\.name) == ["B", "A", "C"])
        // 交换到同一位置不产生命令
        #expect(try !actions.handleMove(from: IndexSet(integer: 0), toOffset: 1))
        #expect(try !actions.handleMove(from: IndexSet(integer: 5), toOffset: 0))
        #expect(try !actions.moveLayer(b.id, toDisplayIndex: 9))

        // 上移一层：A 从显示索引 1 到 0
        let a = actions.displayLayers[1]
        #expect(try actions.moveLayer(a.id, byDisplayDelta: -1))
        #expect(actions.displayLayers.map(\.name) == ["A", "B", "C"])
        // 已在顶层继续上移返回 false
        #expect(try !actions.moveLayer(a.id, byDisplayDelta: -1))

        // 删除图层（确认后）
        try await actions.removeLayer(a.id)
        #expect(store.layers.map(\.name) == ["C", "B"], "引擎顺序底层在上，剩余 C、B")
        #expect(actions.displayLayers.map(\.name) == ["B", "C"])
        #expect(store.selection.activeLayer == b.id, "删除非活动图层不影响活动图层")
    }

    @Test("千级图层：显示顺序映射保持线性可用")
    func thousandLayers() throws {
        let store = try EngineStore(throttle: .zero)
        for index in 0..<1000 {
            try store.execute("layer.add", params: ["name": "L\(index)"])
        }
        let actions = TOCActions(store: store)
        let display = actions.displayLayers
        #expect(store.layers.count == 1000)
        #expect(display.count == 1000)
        #expect(display.first?.name == "L999")
        #expect(display.last?.name == "L0")
        #expect(TOCModel.displayIndex(ofLayerID: 1, in: store.layers) == 999)
        #expect(TOCModel.engineTargetIndex(displayDestination: 0, count: 1000) == 999)
        // 把最底层 L0 移到顶层（display 999 → 0）
        let moved = try actions.moveLayer(1, toDisplayIndex: 0)
        #expect(moved)
        #expect(actions.displayLayers.first?.name == "L0")
        #expect(store.layers.last?.name == "L0")
    }
}