import Foundation
import Testing
@testable import HGISKit

@MainActor
@Suite("命令面板")
struct CommandPaletteTests {
    private func makeDefaults() -> (UserDefaults, String) {
        let suffix = UUID().uuidString
        let suite = "hgis.tests.commandpalette.\(suffix)"
        let defaults = UserDefaults(suiteName: suite)!
        defaults.removePersistentDomain(forName: suite)
        return (defaults, "t.\(suffix).")
    }

    private func makeController(
        store: EngineStore?,
        defaults: UserDefaults,
        prefix: String,
        openDataHandler: (@MainActor () -> Void)? = nil,
        confirmHandler: (@MainActor (EngineCommandInfo) async -> Bool)? = nil
    ) -> (CommandPaletteController, DockLayout, MapInteractionController, AppearanceStore) {
        let dock = DockLayout(defaults: defaults, keyPrefix: prefix + "dock.")
        let appearance = AppearanceStore(defaults: defaults, key: prefix + "appearance")
        let interaction = MapInteractionController(store: store)
        let fileOpen = store.map {
            FileOpenController(store: $0, recents: RecentFilesStore(defaults: defaults, key: prefix + "recent"))
        }
        let controller = CommandPaletteController(
            store: store,
            dock: dock,
            mapInteraction: interaction,
            fileOpen: fileOpen,
            appearance: appearance,
            defaults: defaults,
            recentKey: prefix + "palette.recent",
            openDataHandler: openDataHandler,
            confirmHandler: confirmHandler
        )
        return (controller, dock, interaction, appearance)
    }

    @Test("目录包含全部引擎注册命令、应用动作与快捷键展示")
    func catalogIncludesRegisteredCommands() throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        let (controller, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)

        let engineEntries = controller.entries.filter { $0.source == .engine }
        #expect(engineEntries.count == store.commands.count)
        let entryIDs = Set(controller.entries.map(\.id))
        for command in store.commands {
            #expect(entryIDs.contains(command.id), "缺少引擎命令 \(command.id)")
        }
        #expect(entryIDs.contains("panel.toggle.toc"))
        #expect(entryIDs.contains("view.zoomIn"))
        #expect(entryIDs.contains("appearance.dark"))
        #expect(entryIDs.contains("edit.undo"))
        #expect(entryIDs.contains("app.about"))

        let open = try #require(controller.entries.first { $0.id == "layer.open_file" })
        #expect(open.title == "打开数据文件")
        #expect(open.shortcut == "⌘O")
        #expect(open.action == .openData)
        #expect(!open.requiresInput)
        #expect(open.fields.isEmpty)

        let add = try #require(controller.entries.first { $0.id == "layer.add" })
        #expect(add.requiresInput)
        #expect(add.fields.count == 4)
        #expect(add.source == .engine)

        let viewSet = try #require(controller.entries.first { $0.id == "view.set" })
        #expect(!viewSet.requiresInput, "全部可选参数的视图命令直接按默认值执行")

        let zoomIn = try #require(controller.entries.first { $0.id == "view.zoomIn" })
        #expect(zoomIn.shortcut == "⌘=")
        #expect(zoomIn.title == "放大")
        #expect(zoomIn.category == "视图")

        // 不重复的条目 ID
        #expect(Set(controller.entries.map(\.id)).count == controller.entries.count)
    }

    @Test("搜索：中文标题、命令 ID、关键词、大小写与无结果")
    func searchRanking() throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        let (controller, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)

        controller.setQuery("打开")
        #expect(controller.filteredEntries.first?.id == "layer.open_file")
        #expect(controller.filteredEntries.allSatisfy { entry in
            CommandPaletteSearch.score(entry, query: "打开") != nil
        })

        controller.setQuery("layer.add")
        #expect(controller.filteredEntries.first?.id == "layer.add")

        controller.setQuery("GPKG")
        #expect(controller.filteredEntries.contains { $0.id == "layer.open_file" })

        controller.setQuery("ZOOM")
        let zoomResults = controller.filteredEntries.map(\.id)
        #expect(zoomResults.contains("view.zoomIn"))
        #expect(zoomResults.contains("view.zoomOut"))

        controller.setQuery("  ")
        #expect(controller.filteredEntries.count == controller.entries.count)

        controller.setQuery("完全不存在命令xyz")
        #expect(controller.filteredEntries.isEmpty)
        #expect(controller.selectedEntry == nil)
        #expect(!CommandPaletteController.noResultsTitle.isEmpty)
        #expect(CommandPaletteController.noResultsHint.contains("命令 ID"))

        // 多词 AND 匹配
        controller.setQuery("图层 可见性")
        #expect(controller.filteredEntries.contains { $0.id == "layer.set_visibility" })
    }

    @Test("排序：空查询与同分时最近使用优先，并跨实例持久化")
    func recentOrderingAndPersistence() throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        let (controller, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)
        #expect(controller.recentIDs.isEmpty)

        controller.recordUse("view.zoomIn")
        controller.recordUse("panel.toggle.toc")
        #expect(controller.recentIDs == ["panel.toggle.toc", "view.zoomIn"])

        // 空查询：最近使用按顺序置顶
        let ordered = controller.filteredEntries.map(\.id)
        #expect(ordered.prefix(2) == ["panel.toggle.toc", "view.zoomIn"])
        #expect(ordered.count == controller.entries.count)

        // 同一查询下同分条目：最近使用优先
        controller.setQuery("缩放")
        let before = controller.filteredEntries.map(\.id)
        #expect(before.first == "view.zoomIn" || before.first == "view.zoomOut")
        controller.recordUse("view.zoomOut")
        let after = controller.filteredEntries.map(\.id)
        #expect(after.first == "view.zoomOut")

        // 去重与上限 8 条
        controller.recordUse("view.zoomOut")
        #expect(controller.recentIDs.first == "view.zoomOut")
        #expect(controller.recentIDs.filter { $0 == "view.zoomOut" }.count == 1)
        for index in 0..<12 {
            controller.recordUse("custom.\(index)")
        }
        #expect(controller.recentIDs.count == CommandPaletteController.recentLimit)
        #expect(controller.recentIDs.first == "custom.11")

        // 新实例从 UserDefaults 读取
        let (reloaded, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)
        #expect(reloaded.recentIDs == controller.recentIDs)
    }

    @Test("参数解析：默认值、必填缺失、类型校验、数组与枚举")
    func paramParsing() throws {
        let fields = [
            EngineParamField(name: "name", kind: "string", required: true, description: "图层名称"),
            EngineParamField(name: "count", kind: "integer", required: true),
            EngineParamField(name: "ratio", kind: "number", required: false),
            EngineParamField(name: "visible", kind: "boolean", required: false, defaultJSON: "true"),
            EngineParamField(name: "ids", kind: "array:integer", required: false, defaultJSON: "[1,2]"),
            EngineParamField(name: "mode", kind: "enum", required: false, defaultJSON: "\"fast\"", enumValues: ["fast", "slow"]),
        ]
        let defaults = CommandPaletteParamBuilder.defaultValues(fields: fields)
        #expect(defaults["name"] == "")
        #expect(defaults["visible"] == "true")
        #expect(defaults["ids"] == "1,2")
        #expect(defaults["mode"] == "fast")

        var values = defaults
        values["name"] = "道路"
        values["count"] = "3"
        values["ratio"] = "1.5"
        values["ids"] = "1, 3，5"
        let params = try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        #expect(params["name"] as? String == "道路")
        #expect(params["count"] as? Int == 3)
        #expect(params["ratio"] as? Double == 1.5)
        #expect(params["visible"] as? Bool == true)
        #expect(params["ids"] as? [Int] == [1, 3, 5])
        #expect(params["mode"] as? String == "fast")

        // 缺失必填
        values["name"] = "  "
        #expect(throws: CommandPaletteInputError.self) {
            try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        }
        do {
            _ = try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        } catch {
            #expect(error.localizedDescription.contains("请填写"))
            #expect(error.localizedDescription.contains("图层名称"))
        }

        // 整数非法
        values["name"] = "道路"
        values["count"] = "abc"
        do {
            _ = try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
            Issue.record("应拒绝非整数")
        } catch {
            #expect(error.localizedDescription.contains("整数"))
        }

        // 枚举非法 / 布尔非法 / 数组元素非法
        values["count"] = "1"
        values["mode"] = "unknown"
        #expect(throws: CommandPaletteInputError.self) {
            try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        }
        values["mode"] = "fast"
        values["visible"] = "maybe"
        #expect(throws: CommandPaletteInputError.self) {
            try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        }
        values["visible"] = "否"
        values["ids"] = "1,x"
        #expect(throws: CommandPaletteInputError.self) {
            try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        }
        values["ids"] = "1,2"
        let parsed = try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        #expect(parsed["visible"] as? Bool == false)

        // 可选字段留空被省略
        values["ratio"] = ""
        values["ids"] = ""
        let omitted = try CommandPaletteParamBuilder.buildParams(fields: fields, values: values)
        #expect(omitted["ratio"] == nil)
        #expect(omitted["ids"] == nil)

        // 字面值默认文本
        let literal = EngineParamField(name: "label", kind: "string", required: false, defaultJSON: "\"带空格 文本\"")
        #expect(CommandPaletteParamBuilder.defaultText(for: literal) == "带空格 文本")
    }

    @Test("执行注册命令：参数表单、校验失败、成功与最近使用")
    func executeRegisteredCommandWithForm() async throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        let (controller, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)
        controller.show()

        let add = try #require(controller.entries.first { $0.id == "layer.add" })
        await controller.activate(add)
        #expect(controller.pendingEntry?.id == "layer.add")
        #expect(controller.fieldValues["visible"] == "true")

        // 必填缺失：提示错误、保持表单、不改引擎状态
        await controller.submitPending()
        #expect(controller.errorMessage?.contains("请填写") == true)
        #expect(controller.pendingEntry?.id == "layer.add")
        #expect(store.layers.isEmpty)
        #expect(controller.recentIDs.isEmpty)

        // 填写后成功执行：经引擎命令总线、关闭面板、记录最近使用
        controller.setFieldValue("name", "道路")
        controller.setFieldValue("symbol", "line:red")
        await controller.submitPending()
        #expect(controller.errorMessage == nil)
        #expect(controller.pendingEntry == nil)
        #expect(!controller.isPresented)
        #expect(store.layers.count == 1)
        #expect(store.layers[0].name == "道路")
        #expect(store.layers[0].symbol == "line:red")
        #expect(controller.recentIDs.first == "layer.add")
        #expect(store.history.undoLabel == "添加图层")

        // 类型错误不执行（layer.set_visibility 的 layer_id 非整数）
        let visibility = try #require(controller.entries.first { $0.id == "layer.set_visibility" })
        await controller.activate(visibility)
        #expect(controller.pendingEntry?.id == "layer.set_visibility")
        controller.setFieldValue("layer_id", "abc")
        await controller.submitPending()
        #expect(controller.errorMessage?.contains("整数") == true)
        #expect(store.layers[0].visible == true)

        // 修正后执行成功（默认布尔值来自表单）
        controller.setFieldValue("layer_id", "1")
        controller.setFieldValue("visible", "false")
        await controller.submitPending()
        #expect(store.layers[0].visible == false)
        #expect(controller.recentIDs.first == "layer.set_visibility")
    }

    @Test("破坏性命令确认：拒绝时保持状态并提示，确认后执行")
    func confirmationHandling() async throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "待删除"])
        let (defaults, prefix) = makeDefaults()
        let (denied, _, _, _) = makeController(
            store: store,
            defaults: defaults,
            prefix: prefix,
            confirmHandler: { _ in false }
        )
        denied.show()
        let remove = try #require(denied.entries.first { $0.id == "layer.remove" })
        await denied.activate(remove)
        #expect(denied.pendingEntry?.id == "layer.remove")
        denied.setFieldValue("layer_id", "1")
        await denied.submitPending()
        #expect(denied.errorMessage?.contains("已取消需要确认") == true)
        #expect(denied.pendingEntry?.id == "layer.remove", "拒绝后仍留在表单，可再次提交")
        #expect(store.layers.count == 1)
        #expect(denied.recentIDs.isEmpty)

        var asked: [String] = []
        let (allowed, _, _, _) = makeController(
            store: store,
            defaults: defaults,
            prefix: prefix,
            confirmHandler: { info in
                asked.append(info.id)
                return true
            }
        )
        allowed.show()
        let remove2 = try #require(allowed.entries.first { $0.id == "layer.remove" })
        await allowed.activate(remove2)
        allowed.setFieldValue("layer_id", "1")
        await allowed.submitPending()
        #expect(asked == ["layer.remove"])
        #expect(allowed.errorMessage == nil)
        #expect(!allowed.isPresented)
        #expect(store.layers.isEmpty)
        #expect(allowed.recentIDs.first == "layer.remove")
    }

    @Test("应用动作：缩放、面板、外观、撤销重做与打开数据入口")
    func applicationActions() async throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        var openCalls = 0
        let (controller, dock, _, appearance) = makeController(
            store: store,
            defaults: defaults,
            prefix: prefix,
            openDataHandler: { openCalls += 1 }
        )
        controller.show()

        let zoomIn = try #require(controller.entries.first { $0.id == "view.zoomIn" })
        await controller.activate(zoomIn)
        #expect(!controller.isPresented)
        #expect(abs(store.view.scale - 1.25) < 1e-9)
        #expect(controller.recentIDs.first == "view.zoomIn")

        let toc = try #require(controller.entries.first { $0.id == "panel.toggle.toc" })
        controller.show()
        await controller.activate(toc)
        #expect(!dock.isVisible(.toc))
        controller.show()
        await controller.activate(toc)
        #expect(dock.isVisible(.toc))

        let dark = try #require(controller.entries.first { $0.id == "appearance.dark" })
        controller.show()
        await controller.activate(dark)
        #expect(appearance.selection == .dark)

        let open = try #require(controller.entries.first { $0.id == "layer.open_file" })
        controller.show()
        await controller.activate(open)
        #expect(openCalls == 1)
        #expect(!controller.isPresented)
        #expect(controller.recentIDs.first == "layer.open_file")

        // 无历史时的撤销给出提示且不关闭面板
        controller.show()
        let undo = try #require(controller.entries.first { $0.id == "edit.undo" })
        await controller.activate(undo)
        #expect(controller.errorMessage?.contains("没有可撤销") == true)
        #expect(controller.isPresented)

        // 有历史时撤销/重做经引擎执行
        try store.execute("layer.add", params: ["name": "A"])
        controller.show()
        await controller.activate(undo)
        #expect(store.layers.isEmpty)
        #expect(!controller.isPresented)
        #expect(controller.recentIDs.first == "edit.undo")

        controller.show()
        let redo = try #require(controller.entries.first { $0.id == "edit.redo" })
        await controller.activate(redo)
        #expect(store.layers.map(\.name) == ["A"])
        #expect(controller.recentIDs.first == "edit.redo")
    }

    @Test("键盘导航：循环移动选中项，空格与空结果安全")
    func keyboardSelection() async throws {
        let store = try EngineStore(throttle: .zero)
        let (defaults, prefix) = makeDefaults()
        let (controller, _, _, _) = makeController(store: store, defaults: defaults, prefix: prefix)
        controller.show()
        let count = controller.filteredEntries.count
        #expect(controller.selectedIndex == 0)
        controller.moveSelection(-1)
        #expect(controller.selectedIndex == count - 1)
        controller.moveSelection(1)
        #expect(controller.selectedIndex == 0)
        #expect(controller.selectedEntry == controller.filteredEntries[0])

        controller.setQuery("不存在的命令zzz")
        controller.moveSelection(1)
        #expect(controller.selectedIndex == 0)
        #expect(controller.selectedEntry == nil)
        controller.setQuery("zoom")
        #expect(controller.selectedIndex == 0, "修改查询重置选中项")

        // 空结果时激活选中项无副作用
        controller.setQuery("不存在的命令zzz")
        await controller.activateSelected()
        #expect(controller.pendingEntry == nil)
        #expect(controller.errorMessage == nil)

        // 关闭清理临时状态
        controller.show()
        controller.setQuery("打开")
        controller.close()
        #expect(!controller.isPresented)
        #expect(controller.query.isEmpty)
        #expect(controller.selectedIndex == 0)
        #expect(controller.pendingEntry == nil)
        #expect(controller.fieldValues.isEmpty)
    }
}
