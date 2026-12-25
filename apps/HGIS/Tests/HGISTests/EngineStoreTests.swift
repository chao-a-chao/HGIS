import Foundation
import HGISFFI
@testable import HGISKit
import Testing

@Suite("引擎状态 Store")
@MainActor
struct EngineStoreTests {
    @Test("默认 Store 投影引擎初始状态与命令元数据")
    func defaultStoreProjectsEngineState() throws {
        let store = try EngineStore(throttle: .zero)
        #expect(store.project.name == "未命名工程")
        #expect(store.project.path == nil)
        #expect(store.layers.isEmpty)
        #expect(store.selection == .empty)
        #expect(store.view.scale == 1.0)
        #expect(store.history == .empty)
        #expect(store.lastError == nil)
        #expect(store.projectionPasses == 0)
        #expect(store.isSubscribed)
        #expect(store.commands.count == 7)

        let remove = store.commandInfo("layer.remove")
        #expect(remove?.requiresConfirmation == true)
        let add = store.commandInfo("layer.add")
        #expect(add?.title == "添加图层")
        #expect(add?.params.count == 4)
        #expect(add?.params.first?.name == "name")
        #expect(add?.params.first?.kind == "string")
        #expect(add?.params.first?.required == true)
        #expect(add?.params.first(where: { $0.name == "visible" })?.defaultJSON == "true")
        let featureIDs = store.commandInfo("layer.select_features")?.params.first(where: { $0.name == "feature_ids" })
        #expect(featureIDs?.kind == "array:integer")
        #expect(store.commandInfo("no.such") == nil)
    }

    @Test("图层增删、可见性、顺序与选择事件驱动 Store 投影")
    func layerEventsDriveStoreProjection() throws {
        let store = try EngineStore(throttle: .zero)

        let added = try store.execute("layer.add", params: ["name": "道路"])
        #expect(added.commandId == "layer.add")
        #expect(added.events.count == 1)
        #expect(store.layers.count == 1)
        #expect(store.layers[0].id == 1)
        #expect(store.layers[0].name == "道路")
        #expect(store.layers[0].visible)
        #expect(store.history.canUndo)
        #expect(store.history.undoLabel == "添加图层")
        #expect(store.projectionPasses == 1)

        try store.execute("layer.add", params: ["name": "水系"])
        #expect(store.layers.map(\.id) == [1, 2])
        #expect(store.layer(id: 2)?.name == "水系")

        try store.execute("layer.set_visibility", params: ["layer_id": 2, "visible": false])
        #expect(store.layer(id: 2)?.visible == false)
        #expect(store.layer(id: 1)?.visible == true)

        try store.execute("layer.reorder", params: ["layer_id": 2, "index": 0])
        #expect(store.layers.map(\.id) == [2, 1])

        try store.execute(
            "layer.select_features",
            params: ["layer_id": 1, "feature_ids": [5, 3, 5]]
        )
        #expect(store.selection.activeLayer == 1)
        #expect(store.selection.featureIDs(for: 1) == [3, 5], "投影按引擎约定规范化：排序去重")
        #expect(store.selection.featureCount == 2)

        // 删除活动图层：图层消失，选择集与活动图层同步清理
        try store.execute("layer.remove", params: ["layer_id": 1], confirm: true)
        #expect(store.layers.map(\.id) == [2])
        #expect(store.selection == .empty)
        #expect(store.projectionPasses == 6, "每条命令投影一次")
    }

    @Test("破坏性命令需确认；确认回调拒绝时不执行")
    func destructiveCommandRequiresConfirmation() async throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "道路"])

        do {
            try store.execute("layer.remove", params: ["layer_id": 1])
            Issue.record("未确认的 layer.remove 应当失败")
        } catch let error as EngineError {
            guard case .invalidInput(let message) = error else {
                Issue.record("期望 invalidInput，实际 \(error)")
                return
            }
            #expect(message.contains("需要确认"))
        }
        #expect(store.layers.count == 1, "失败不应改变投影状态")
        #expect(store.lastError?.contains("需要确认") == true)

        // 确认回调拒绝：不执行，也不改变状态
        await #expect(throws: EngineError.confirmationDenied(commandId: "layer.remove")) {
            try await store.executeWithConfirmation("layer.remove", params: ["layer_id": 1]) { _ in
                false
            }
        }
        #expect(store.layers.count == 1)

        // 确认回调同意：执行并投影
        let removed = try await store.executeWithConfirmation(
            "layer.remove",
            params: ["layer_id": 1]
        ) { info in
            info.id == "layer.remove" && info.requiresConfirmation
        }
        #expect(removed.commandId == "layer.remove")
        #expect(store.layers.isEmpty)
        #expect(store.lastError == nil)

        // 非破坏性命令不触发确认回调
        var asked = false
        try await store.executeWithConfirmation("layer.add", params: ["name": "水系"]) { _ in
            asked = true
            return true
        }
        #expect(!asked)
        #expect(store.layers.count == 1)
    }

    @Test("撤销与重做还原投影状态并更新历史摘要")
    func undoRedoRestoreProjection() throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "A"])
        try store.execute("layer.add", params: ["name": "B"])
        #expect(store.layers.map(\.name) == ["A", "B"])
        let passes = store.projectionPasses

        let undone = try store.undo()
        #expect(undone?.action == "undo")
        #expect(undone?.label == "添加图层")
        #expect(store.layers.map(\.name) == ["A"])
        #expect(store.history.canUndo)
        #expect(store.history.canRedo)
        #expect(store.history.redoLabel == "添加图层")
        #expect(store.projectionPasses == passes + 1)

        let redone = try store.redo()
        #expect(redone?.action == "redo")
        #expect(store.layers.map(\.name) == ["A", "B"])
        #expect(!store.history.canRedo)

        try store.undo()
        try store.undo()
        #expect(store.layers.isEmpty)
        #expect(!store.history.canUndo)
        #expect(try store.undo() == nil, "无可撤销记录返回 nil")
    }

    @Test("异步命令封装与可读错误")
    func asyncExecuteAndReadableErrors() async throws {
        let store = try EngineStore(throttle: .zero)
        let added = try await store.executeAsync("layer.add", params: ["name": "道路"])
        #expect(added.valueJSON?.contains("\"layer_id\":1") == true)
        #expect(store.layers.count == 1)

        do {
            try await store.executeAsync("no.such")
            Issue.record("未知命令应当失败")
        } catch let error as EngineError {
            #expect(error.errorDescription?.contains("未知命令") == true)
        }

        do {
            try await store.executeAsync("layer.set_visibility", params: ["layer_id": 999, "visible": true])
            Issue.record("图层不存在应当失败")
        } catch let error as EngineError {
            #expect(error.errorDescription?.contains("999") == true)
        }

        do {
            try await store.executeAsync("layer.add", params: ["name": Date()])
            Issue.record("不可序列化参数应当失败")
        } catch let error as EngineError {
            #expect(error.errorDescription?.contains("JSON") == true)
        }

        #expect(store.lastError != nil, "失败会记录 lastError")
        try await store.executeAsync("layer.set_visibility", params: ["layer_id": 1, "visible": false])
        #expect(store.lastError == nil, "成功后清空 lastError")
    }

    @Test("节流窗口内的高频事件合并为一次投影")
    func throttleCoalescesEvents() async throws {
        let store = try EngineStore(throttle: .milliseconds(40))
        try store.execute("layer.add", params: ["name": "A"])
        try store.execute("layer.add", params: ["name": "B"])
        try store.execute("layer.add", params: ["name": "C"])
        #expect(store.layers.isEmpty, "节流窗口未到，投影尚未执行")
        #expect(store.projectionPasses == 0)
        #expect(store.history.undoDepth == 3, "历史摘要随命令结果立即更新")

        // 固定 sleep 在 CI 高负载下会因 MainActor 任务被延后而抖动，改为轮询等待投影完成
        await waitUntil(timeout: .seconds(3)) { store.projectionPasses >= 1 }
        #expect(store.layers.map(\.name) == ["A", "B", "C"])
        #expect(store.projectionPasses == 1, "三批事件合并为一次投影")

        // 手动刷新立即投影待处理事件
        try store.execute("layer.add", params: ["name": "D"])
        store.flushPendingEvents()
        #expect(store.layers.count == 4)
        #expect(store.projectionPasses == 2)
    }

    @Test("取消订阅后引擎事件不再驱动 Store")
    func unsubscribeStopsProjection() throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "A"])
        #expect(store.layers.count == 1)

        store.unsubscribe()
        #expect(!store.isSubscribed)
        try store.execute("layer.add", params: ["name": "B"])
        #expect(store.layers.count == 1, "已取消订阅，不再收到 LayerAdded")
        #expect(store.history.undoDepth == 2, "历史摘要仍随命令结果更新")
    }

    @Test("选择集规范化与投影辅助")
    func selectionNormalization() {
        let selection = EngineSelection(
            activeLayer: 2,
            selected: [1: [5, 3, 5], 2: [9], 3: []]
        )
        #expect(selection.featureIDs(for: 1) == [3, 5])
        #expect(selection.featureIDs(for: 2) == [9])
        #expect(selection.featureIDs(for: 3).isEmpty)
        #expect(selection.featureCount == 3)
        #expect(selection.selected[3] == nil, "空列表不保留")

        let removed = selection.removingLayer(2)
        #expect(removed.activeLayer == nil, "删除活动图层后清空活动图层")
        #expect(removed.featureIDs(for: 2).isEmpty)
        #expect(removed.featureIDs(for: 1) == [3, 5])
        #expect(removed.featureCount == 2)
    }
}

/// 轮询等待异步条件成立，超时记为测试失败；用于替代易受 CI 负载影响的固定 `Task.sleep`。
@MainActor
private func waitUntil(
    timeout: Duration,
    interval: Duration = .milliseconds(10),
    _ condition: () -> Bool
) async {
    let deadline = ContinuousClock.now + timeout
    while !condition() {
        if ContinuousClock.now >= deadline {
            Issue.record("等待条件超时（\(timeout)）")
            return
        }
        try? await Task.sleep(for: interval)
    }
}
