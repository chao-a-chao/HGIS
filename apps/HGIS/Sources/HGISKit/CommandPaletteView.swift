import SwiftUI

/// 命令面板浮层：搜索、键盘导航、最近使用标记、快捷键展示与参数表单。
public struct CommandPaletteOverlay: View {
    let controller: CommandPaletteController
    @FocusState private var searchFocused: Bool

    public init(controller: CommandPaletteController) {
        self.controller = controller
    }

    public var body: some View {
        ZStack {
            Color.black.opacity(0.16)
                .ignoresSafeArea()
                .onTapGesture { controller.close() }

            VStack(spacing: 0) {
                if let entry = controller.pendingEntry {
                    CommandPaletteForm(entry: entry, controller: controller)
                } else {
                    searchHeader
                    Divider()
                    resultsList
                }
                Divider()
                footer
            }
            .frame(maxWidth: 620)
            .background(
                VisualEffectBackground(material: .popover, blendingMode: .withinWindow)
                    .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(Color.primary.opacity(0.10), lineWidth: 1)
            )
            .shadow(color: Color.black.opacity(0.28), radius: 26, x: 0, y: 12)
            .padding(.horizontal, 24)
            .padding(.top, 80)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            .onExitCommand { handleEscape() }
        }
        .onAppear {
            DispatchQueue.main.async { searchFocused = true }
        }
    }

    private func handleEscape() {
        if controller.pendingEntry != nil {
            controller.cancelPending()
            DispatchQueue.main.async { searchFocused = true }
        } else {
            controller.close()
        }
    }

    // MARK: - 搜索栏

    private var searchHeader: some View {
        HStack(spacing: 10) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(.secondary)
            TextField(
                "搜索命令、分类或命令 ID…",
                text: Binding(
                    get: { controller.query },
                    set: { controller.setQuery($0) }
                )
            )
            .textFieldStyle(.plain)
            .font(.system(size: 16))
            .focused($searchFocused)
            .onSubmit {
                Task { await controller.activateSelected() }
            }
            .onKeyPress(.upArrow) {
                controller.moveSelection(-1)
                return .handled
            }
            .onKeyPress(.downArrow) {
                controller.moveSelection(1)
                return .handled
            }
            .onKeyPress(.escape) {
                if controller.pendingEntry != nil {
                    controller.cancelPending()
                } else {
                    controller.close()
                }
                return .handled
            }
            if !controller.query.isEmpty {
                Button {
                    controller.setQuery("")
                    searchFocused = true
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("清除搜索")
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 46)
    }

    // MARK: - 结果列表

    private var resultsList: some View {
        let results = controller.filteredEntries
        return Group {
            if results.isEmpty {
                noResults
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 2) {
                            ForEach(Array(results.enumerated()), id: \.element.id) { index, entry in
                                CommandPaletteRow(
                                    entry: entry,
                                    selected: index == min(max(controller.selectedIndex, 0), results.count - 1),
                                    isRecent: controller.recentIDs.contains(entry.id)
                                )
                                .id(entry.id)
                                .onTapGesture {
                                    Task { await controller.activate(entry) }
                                }
                            }
                        }
                        .padding(6)
                    }
                    .frame(maxHeight: 360)
                    .onChange(of: controller.selectedIndex) { _, _ in
                        guard let id = controller.selectedEntry?.id else { return }
                        withAnimation(.easeOut(duration: 0.08)) {
                            proxy.scrollTo(id, anchor: .center)
                        }
                    }
                }
            }
        }
    }

    private var noResults: some View {
        VStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 24))
                .foregroundStyle(.tertiary)
            Text(CommandPaletteController.noResultsTitle)
                .font(.system(size: 14, weight: .medium))
            Text(CommandPaletteController.noResultsHint)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
            if !controller.query.isEmpty {
                Button("清空搜索") {
                    controller.setQuery("")
                    searchFocused = true
                }
                .controlSize(.small)
                .padding(.top, 2)
            }
        }
        .padding(.horizontal, 24)
        .padding(.vertical, 34)
        .frame(maxWidth: .infinity)
    }

    // MARK: - 底部提示

    private var footer: some View {
        HStack(spacing: 12) {
            if controller.pendingEntry != nil {
                Label("填写参数后按 ↵ 执行，esc 返回命令列表", systemImage: "slider.horizontal.3")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                Spacer()
            } else {
                HStack(spacing: 10) {
                    hintItem("↑↓", "选择")
                    hintItem("↵", "执行")
                    hintItem("esc", "关闭")
                }
                Spacer()
                if !controller.query.isEmpty {
                    Text("\(controller.filteredEntries.count) 条结果")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                } else {
                    Text("\(controller.entries.count) 条命令")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 32)
    }

    private func hintItem(_ key: String, _ title: String) -> some View {
        HStack(spacing: 4) {
            Text(key)
                .font(.system(size: 10, weight: .medium, design: .monospaced))
                .padding(.horizontal, 5)
                .padding(.vertical, 2)
                .background(
                    RoundedRectangle(cornerRadius: 4, style: .continuous)
                        .fill(Color.primary.opacity(0.08))
                )
            Text(title)
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
    }
}

/// 单条命令结果行。
struct CommandPaletteRow: View {
    let entry: CommandPaletteEntry
    let selected: Bool
    let isRecent: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: entry.icon)
                .font(.system(size: 14, weight: .medium))
                .frame(width: 22)
                .foregroundStyle(selected ? Color.white : Color.accentColor)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 6) {
                    Text(entry.title)
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(selected ? Color.white : Color.primary)
                        .lineLimit(1)
                    if isRecent {
                        Text("最近")
                            .font(.system(size: 9, weight: .medium))
                            .padding(.horizontal, 4)
                            .padding(.vertical, 1)
                            .background(
                                Capsule().fill(Color.white.opacity(selected ? 0.25 : 0.12))
                            )
                            .foregroundStyle(selected ? Color.white.opacity(0.95) : Color.secondary)
                    }
                }
                Text(entry.subtitle)
                    .font(.system(size: 11))
                    .foregroundStyle(selected ? Color.white.opacity(0.82) : Color.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            if entry.requiresInput {
                Image(systemName: "slider.horizontal.3")
                    .font(.system(size: 10))
                    .foregroundStyle(selected ? Color.white.opacity(0.75) : Color.secondary)
                    .help("需要填写参数")
            }
            Text(entry.category)
                .font(.system(size: 10))
                .foregroundStyle(selected ? Color.white.opacity(0.85) : Color.secondary)
                .lineLimit(1)
            if let shortcut = entry.shortcut {
                Text(shortcut)
                    .font(.system(size: 11, weight: .medium, design: .rounded))
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        RoundedRectangle(cornerRadius: 5, style: .continuous)
                            .fill(selected ? Color.white.opacity(0.22) : Color.primary.opacity(0.08))
                    )
                    .foregroundStyle(selected ? Color.white : Color.primary.opacity(0.85))
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(selected ? Color.accentColor : Color.clear)
        )
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(entry.title)，\(entry.category)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// 命令参数表单。
struct CommandPaletteForm: View {
    let entry: CommandPaletteEntry
    let controller: CommandPaletteController

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: entry.icon)
                    .font(.system(size: 18, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(entry.title)
                            .font(.system(size: 15, weight: .semibold))
                        if entry.requiresConfirmation {
                            Label("需确认", systemImage: "exclamationmark.triangle.fill")
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.orange)
                        }
                    }
                    Text(entry.subtitle)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
                Spacer(minLength: 8)
                Text(entry.id)
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(.tertiary)
                    .lineLimit(1)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(entry.fields, id: \.name) { field in
                        CommandPaletteFieldRow(
                            field: field,
                            value: controller.fieldValues[field.name] ?? "",
                            onChange: { controller.setFieldValue(field.name, $0) },
                            onSubmit: { Task { await controller.submitPending() } }
                        )
                    }
                    if let error = controller.errorMessage {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .font(.system(size: 12))
                            .foregroundStyle(.red)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(14)
            }
            .frame(maxHeight: 320)
            Divider()
            HStack(spacing: 10) {
                Text("参数校验与执行由引擎完成")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                Spacer()
                Button("返回") {
                    controller.cancelPending()
                }
                .keyboardShortcut(.cancelAction)
                Button("执行") {
                    Task { await controller.submitPending() }
                }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
            }
            .padding(.horizontal, 14)
            .frame(height: 44)
        }
    }
}

/// 单个参数输入控件（按字段类型选择文本框/开关/下拉）。
struct CommandPaletteFieldRow: View {
    let field: EngineParamField
    let value: String
    let onChange: (String) -> Void
    let onSubmit: () -> Void

    private var placeholder: String {
        if let elementKind = field.arrayElementKind {
            return elementKind == "integer" || elementKind == "number" ? "多个数字用逗号分隔" : "多个值用逗号分隔"
        }
        switch field.kind {
        case "integer": return "整数"
        case "number": return "数字"
        case "boolean": return "true / false"
        default: return field.name
        }
    }

    private var kindHint: String? {
        if let elementKind = field.arrayElementKind {
            return "数组（\(elementKind)，用逗号分隔）"
        }
        switch field.kind {
        case "integer": return "整数"
        case "number": return "数字"
        default: return nil
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            switch field.kind {
            case "boolean":
                Toggle(isOn: Binding(
                    get: { value.lowercased() == "true" || value == "1" },
                    set: { onChange($0 ? "true" : "false") }
                )) {
                    fieldLabel
                }
                .toggleStyle(.switch)
                .controlSize(.small)
            case "enum":
                HStack(spacing: 8) {
                    fieldLabel
                    Spacer()
                    Picker("", selection: Binding(
                        get: { value.isEmpty ? (field.enumValues.first ?? "") : value },
                        set: { onChange($0) }
                    )) {
                        ForEach(field.enumValues, id: \.self) { option in
                            Text(option).tag(option)
                        }
                    }
                    .labelsHidden()
                    .frame(minWidth: 140)
                }
            default:
                fieldLabel
                TextField(placeholder, text: Binding(
                    get: { value },
                    set: { onChange($0) }
                ))
                .textFieldStyle(.roundedBorder)
                .onSubmit(onSubmit)
                if let hint = kindHint {
                    Text(hint)
                        .font(.system(size: 10))
                        .foregroundStyle(.tertiary)
                }
            }
        }
    }

    private var fieldLabel: some View {
        HStack(spacing: 4) {
            Text(CommandPaletteParamBuilder.label(for: field))
                .font(.system(size: 12, weight: .medium))
            if field.required {
                Text("*")
                    .font(.system(size: 12, weight: .bold))
                    .foregroundStyle(.red)
                    .accessibilityLabel("必填")
            } else {
                Text("可选")
                    .font(.system(size: 10))
                    .foregroundStyle(.tertiary)
            }
        }
    }
}
