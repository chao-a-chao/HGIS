import AppKit
import Combine
import HGISFFI
import QuartzCore
import SwiftUI

/// 画布遥测（状态栏与 HUD 叠加层显示；仅主线程更新）。
public final class CanvasTelemetry: ObservableObject {
    @Published public private(set) var averageFPS: Double = 0
    @Published public private(set) var instantFPS: Double = 0
    @Published public private(set) var frameTimeMS: Double = 0
    @Published public private(set) var width: UInt32 = 0
    @Published public private(set) var height: UInt32 = 0
    @Published public private(set) var scaleFactor: Double = 1
    @Published public private(set) var framesPresented: UInt64 = 0
    @Published public private(set) var surfaceOutdated: UInt64 = 0
    @Published public private(set) var sizeReconfigures: UInt64 = 0
    @Published public private(set) var adapter: String = ""
    @Published public private(set) var format: String = ""
    @Published public private(set) var backend: String = ""
    @Published public private(set) var errorMessage: String?

    /// 是否显示性能 HUD 叠加层（默认显示；由工具栏/快捷键切换）。
    @Published public var showHUD: Bool = true
    /// 最近一次从 Rust 调度器读取的性能 HUD 快照。
    @Published public private(set) var hud: CanvasHud?
    /// HUD 多行文本（等宽显示）。
    @Published public private(set) var hudText: String = ""

    public init() {}

    /// 是否已开始呈现帧。
    public var isRendering: Bool { framesPresented > 0 }

    func update(info: CanvasInfo, stats: CanvasFrameStats?) {
        averageFPS = stats?.averageFps ?? 0
        instantFPS = stats?.instantFps ?? 0
        frameTimeMS = stats?.frameTimeMs ?? 0
        framesPresented = stats?.framesPresented ?? 0
        surfaceOutdated = stats?.surfaceOutdated ?? 0
        sizeReconfigures = stats?.sizeReconfigures ?? 0
        width = info.width
        height = info.height
        scaleFactor = info.scaleFactor
        adapter = info.adapter
        format = info.format
        backend = info.backend
        errorMessage = nil
    }

    public func update(hud: CanvasHud) {
        self.hud = hud
        hudText = hud.text
    }

    func report(error: String) {
        errorMessage = error
    }
}

/// 地图画布视图：NSView 托管 `CAMetalLayer`，由 Rust/wgpu 创建并配置表面，按需清屏/场景呈现。
///
/// - Retina：`CAMetalLayer.contentsScale` 跟随窗口 `backingScaleFactor`，物理像素尺寸按
///   `round(points × scale)` 传给 Rust；表面按物理像素配置；
/// - 窗口缩放：`setFrameSize` / `layout` / `viewDidChangeBackingProperties` 同步调用 Rust `resize`，
///   物理尺寸变化时重建交换链并标脏；表面过期由 Rust 自动重配并重试；
/// - 按需渲染（T0037）：显示链接每帧调用 `renderIfNeeded`；空闲（返回 nil）连续 3 帧后暂停
///   `CADisplayLink`，改为 250ms 定时器轮询（`needsFrame`），外部 `requestRedraw` / 尺寸变化 /
///   清屏色变化 / 模式切换会立即恢复显示链接——空闲时不提交 GPU、不逐帧唤醒主线程；
/// - 遥测：每 6 帧（约 10Hz）刷新一次状态栏与 HUD（`renderer.hud()` 与 Rust 调度器同源）。
@MainActor
public final class MapCanvasView: NSView {
    /// 遥测对象（由外层 SwiftUI 注入，缺省自建）。
    public var telemetry = CanvasTelemetry()
    /// 地图交互控制器（手势/快捷键/光标坐标；由外层注入）。
    public var interaction: MapInteractionController? {
        didSet {
            guard interaction !== oldValue else { return }
            syncInteractionViewport()
            interaction?.attach(store: interaction?.store)
        }
    }

    /// 清屏颜色（RGBA，0...1）。
    public var clearColor: (r: Double, g: Double, b: Double, a: Double) = (0.075, 0.11, 0.16, 1.0) {
        didSet { applyClearColor() }
    }

    /// 当前渲染模式（默认按需）。
    public private(set) var renderMode: RenderModeDto = .onDemand
    /// 是否因连续空闲而暂停了显示链接（测试/调试可读）。
    public private(set) var isIdleSuspended: Bool = false

    /// Rust 画布对象（未挂载窗口或尺寸为 0 时为空）。
    public private(set) var renderer: RenderCanvas?
    /// 最近一次成功读取的表面/设备信息。
    public private(set) var canvasInfo: CanvasInfo?
    /// 最近一次错误描述（渲染/尺寸/初始化失败）。
    public private(set) var lastError: String?

    private var frameLink: CADisplayLink?
    private var idleTimer: Timer?
    private var statsCounter = 0
    private var idleSkipCount = 0
    private var trackingArea: NSTrackingArea?
    private var lastDragViewPoint: MapPoint?
    private var dragMoved = false
    private let idleSkipThreshold = 3
    private let idlePollInterval: TimeInterval = 0.25

    public override var isOpaque: Bool { true }
    public override var acceptsFirstResponder: Bool { true }

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        commonInit()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        wantsLayer = true
        layer = makeBackingLayer()
        configureLayer(scale: NSScreen.main?.backingScaleFactor ?? 1.0)
    }

    /// 由 AppKit 创建后备层：直接返回 `CAMetalLayer`。
    public override func makeBackingLayer() -> CALayer {
        let metalLayer = CAMetalLayer()
        metalLayer.isOpaque = true
        metalLayer.framebufferOnly = true
        metalLayer.presentsWithTransaction = false
        metalLayer.displaySyncEnabled = true
        return metalLayer
    }

    /// 当前托管的 Metal 层。
    public var metalLayer: CAMetalLayer? {
        layer as? CAMetalLayer
    }

    private var backingScaleFactor: CGFloat {
        window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0
    }

    private func configureLayer(scale: CGFloat) {
        metalLayer?.contentsScale = scale
    }

    // MARK: - 生命周期

    public override func viewWillMove(toWindow newWindow: NSWindow?) {
        if newWindow == nil {
            stopDisplayLink()
            stopIdleTimer()
            isIdleSuspended = false
        }
        super.viewWillMove(toWindow: newWindow)
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window != nil {
            window?.acceptsMouseMovedEvents = true
            updateTrackingAreas()
            createRendererIfNeeded()
            startDisplayLink()
            syncInteractionViewport()
        } else {
            stopDisplayLink()
            stopIdleTimer()
            isIdleSuspended = false
            renderer = nil
        }
    }

    public override func viewDidHide() {
        super.viewDidHide()
        stopDisplayLink()
        stopIdleTimer()
        isIdleSuspended = false
    }

    public override func viewDidUnhide() {
        super.viewDidUnhide()
        if window != nil {
            syncSurfaceSize()
            resumeRendering()
        }
    }

    // MARK: - 尺寸与 DPI

    public override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        syncSurfaceSize()
    }

    public override func layout() {
        super.layout()
        syncSurfaceSize()
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        syncSurfaceSize()
    }

    /// 当前视图点尺寸是否有效（宽高均大于 0）。
    public var hasValidSize: Bool {
        bounds.width > 0 && bounds.height > 0
    }

    private func createRendererIfNeeded() {
        if renderer != nil {
            syncSurfaceSize()
            return
        }
        guard window != nil, hasValidSize, let layer = metalLayer else { return }
        let scale = backingScaleFactor
        configureLayer(scale: scale)
        let handle = UInt64(UInt(bitPattern: Unmanaged.passUnretained(layer).toOpaque()))
        do {
            let canvas = try RenderCanvas(
                layerHandle: handle,
                widthPoints: Double(bounds.width),
                heightPoints: Double(bounds.height),
                scaleFactor: Double(scale)
            )
            try canvas.setClearColor(
                r: clearColor.r,
                g: clearColor.g,
                b: clearColor.b,
                a: clearColor.a
            )
            try canvas.setRenderMode(mode: renderMode)
            renderer = canvas
            let info = try canvas.info()
            canvasInfo = info
            telemetry.update(info: info, stats: nil)
            refreshHud()
            lastError = nil
        } catch {
            report(error)
        }
    }

    private func syncInteractionViewport() {
        guard let interaction, window != nil, hasValidSize else { return }
        interaction.updateViewport(
            widthPoints: Double(bounds.width),
            heightPoints: Double(bounds.height),
            scaleFactor: Double(backingScaleFactor)
        )
    }

    private func syncSurfaceSize() {
        guard window != nil else { return }
        syncInteractionViewport()
        let scale = backingScaleFactor
        if metalLayer?.contentsScale != scale {
            configureLayer(scale: scale)
        }
        guard hasValidSize else { return }
        guard let renderer else {
            createRendererIfNeeded()
            return
        }
        do {
            let info = try renderer.resize(
                widthPoints: Double(bounds.width),
                heightPoints: Double(bounds.height),
                scaleFactor: Double(scale)
            )
            canvasInfo = info
            telemetry.update(info: info, stats: nil)
            lastError = nil
            // 尺寸/DPI 变化在 Rust 侧标记 Resize 脏：恢复显示链接确保重绘一次
            resumeRendering()
        } catch {
            report(error)
        }
    }

    // MARK: - 渲染循环（按需）

    private func startDisplayLink() {
        guard frameLink == nil, window != nil, !isHidden else { return }
        let link = displayLink(target: self, selector: #selector(handleDisplayLink(_:)))
        // ProMotion：按屏幕最大刷新率（最高 120Hz）请求帧；60Hz 屏幕仍按 60Hz。
        let maxFPS = Float(max(window?.screen?.maximumFramesPerSecond ?? NSScreen.main?.maximumFramesPerSecond ?? 120, 60))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: maxFPS, preferred: maxFPS)
        link.add(to: .main, forMode: .common)
        frameLink = link
    }

    private func stopDisplayLink() {
        frameLink?.invalidate()
        frameLink = nil
    }

    private func startIdleTimerIfNeeded() {
        guard idleTimer == nil else { return }
        let timer = Timer(
            timeInterval: idlePollInterval,
            target: self,
            selector: #selector(handleIdleTimer(_:)),
            userInfo: nil,
            repeats: true
        )
        RunLoop.main.add(timer, forMode: .common)
        idleTimer = timer
    }

    private func stopIdleTimer() {
        idleTimer?.invalidate()
        idleTimer = nil
    }

    /// 连续空闲：暂停显示链接，改为低频定时器轮询（空闲不耗电）。
    private func suspendDisplayLinkForIdle() {
        stopDisplayLink()
        isIdleSuspended = true
        refreshHud()
        startIdleTimerIfNeeded()
    }

    /// 恢复逐帧渲染：停止空闲定时器并重新启动显示链接。
    private func resumeRendering() {
        stopIdleTimer()
        isIdleSuspended = false
        idleSkipCount = 0
        if window != nil && !isHidden {
            startDisplayLink()
        }
    }

    @objc private func handleDisplayLink(_ link: CADisplayLink) {
        _ = renderIfNeededFrame()
    }

    @objc private func handleIdleTimer(_ timer: Timer) {
        guard let renderer else {
            stopIdleTimer()
            return
        }
        // 切到连续模式或后台有结果/外部请求：恢复逐帧显示链接
        if renderMode == .continuous || ((try? renderer.needsFrame()) ?? false) {
            resumeRendering()
            return
        }
        // 轮询一帧：若被外部标脏，会返回统计并自动恢复显示链接
        _ = renderIfNeededFrame()
    }

    /// 强制渲染一帧并返回统计（清屏；不经过按需调度）。
    ///
    /// 可由测试/手动调用；正常显示由显示链接调用 ``renderIfNeededFrame()``。
    @discardableResult
    public func renderFrame() -> CanvasFrameStats? {
        guard let renderer else { return nil }
        do {
            let stats = try renderer.renderFrame()
            idleSkipCount = 0
            stopIdleTimer()
            isIdleSuspended = false
            refreshTelemetry(stats: stats)
            lastError = nil
            return stats
        } catch {
            report(error)
            return nil
        }
    }

    /// 按需渲染一帧：空闲时返回 nil（不提交 GPU）。
    ///
    /// 连续 3 帧空闲后暂停显示链接并启动 250ms 空闲定时器；外部 `requestRedraw`、尺寸变化、
    /// 清屏色变化或模式切换会恢复显示链接。
    @discardableResult
    public func renderIfNeededFrame() -> CanvasFrameStats? {
        guard let renderer else { return nil }
        do {
            if let stats = try renderer.renderIfNeeded() {
                idleSkipCount = 0
                if isIdleSuspended {
                    resumeRendering()
                }
                refreshTelemetry(stats: stats)
                lastError = nil
                return stats
            }
            idleSkipCount += 1
            if renderMode == .onDemand, idleSkipCount >= idleSkipThreshold {
                suspendDisplayLinkForIdle()
            }
            lastError = nil
            return nil
        } catch {
            report(error)
            return nil
        }
    }

    /// 显式请求重绘（标脏并恢复逐帧显示链接）。
    public func requestRedraw() {
        guard let renderer else { return }
        do {
            try renderer.requestRedraw()
            resumeRendering()
            lastError = nil
        } catch {
            report(error)
        }
    }

    /// 切换渲染模式（默认按需；连续模式每帧渲染，不进入空闲暂停）。
    public func setRenderMode(_ mode: RenderModeDto) {
        renderMode = mode
        do {
            if let renderer {
                try renderer.setRenderMode(mode: mode)
            }
            resumeRendering()
            lastError = nil
        } catch {
            report(error)
        }
    }

    private func refreshTelemetry(stats: CanvasFrameStats) {
        statsCounter += 1
        if statsCounter == 1 || statsCounter % 6 == 0 {
            if let renderer, let info = try? renderer.info() {
                canvasInfo = info
                telemetry.update(info: info, stats: stats)
            }
            refreshHud()
        }
    }

    private func refreshHud() {
        guard let renderer, let hud = try? renderer.hud() else { return }
        telemetry.update(hud: hud)
    }

    // MARK: - 地图交互（T0052）

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let trackingArea {
            removeTrackingArea(trackingArea)
        }
        let options: NSTrackingArea.Options = [
            .mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect,
        ]
        let area = NSTrackingArea(rect: .zero, options: options, owner: self, userInfo: nil)
        addTrackingArea(area)
        trackingArea = area
    }

    /// 事件位置 → 视图点（左上原点、Y 向下、点单位）。
    private func viewPoint(from event: NSEvent) -> MapPoint {
        let local = convert(event.locationInWindow, from: nil)
        return MapPoint(x: Double(local.x), y: Double(bounds.height - local.y))
    }

    private func updateCursor(with event: NSEvent) {
        interaction?.cursorMoved(toViewPoint: viewPoint(from: event))
    }

    public override func mouseMoved(with event: NSEvent) {
        updateCursor(with: event)
    }

    public override func mouseEntered(with event: NSEvent) {
        updateCursor(with: event)
    }

    public override func mouseExited(with event: NSEvent) {
        interaction?.cursorExited()
    }

    /// 鼠标左键拖拽平移；同时更新光标坐标。
    public override func mouseDown(with event: NSEvent) {
        window?.makeFirstResponder(self)
        lastDragViewPoint = viewPoint(from: event)
        dragMoved = false
        updateCursor(with: event)
    }

    public override func mouseDragged(with event: NSEvent) {
        let current = viewPoint(from: event)
        if let last = lastDragViewPoint {
            let dx = current.x - last.x
            let dy = current.y - last.y
            if dx != 0 || dy != 0 {
                if !dragMoved {
                    dragMoved = true
                    interaction?.setInteracting(true)
                }
                interaction?.pan(byViewDeltaX: dx, dy: dy)
            }
        }
        lastDragViewPoint = current
        updateCursor(with: event)
    }

    public override func mouseUp(with event: NSEvent) {
        if dragMoved {
            interaction?.setInteracting(false)
        }
        lastDragViewPoint = nil
        dragMoved = false
        updateCursor(with: event)
    }

    /// 触控板双指滚动平移；鼠标滚轮 / Command·Option + 滚动以光标为锚点缩放。
    public override func scrollWheel(with event: NSEvent) {
        guard let interaction else {
            super.scrollWheel(with: event)
            return
        }
        let point = viewPoint(from: event)
        interaction.cursorMoved(toViewPoint: point)
        let dx = Double(event.scrollingDeltaX)
        let dy = Double(event.scrollingDeltaY)
        let zoomModifier = event.modifierFlags.contains(.command) || event.modifierFlags.contains(.option)
        if event.hasPreciseScrollingDeltas, !zoomModifier {
            if dx != 0 || dy != 0 {
                interaction.setInteracting(true)
                interaction.pan(byViewDeltaX: dx, dy: dy)
                interaction.setInteracting(false)
            }
        } else {
            let unit = (event.hasPreciseScrollingDeltas ? dy * 0.01 : dy * 0.1)
            if unit != 0 {
                let clamped = min(max(unit, -1.5), 1.5)
                interaction.zoom(by: exp(clamped), anchorViewPoint: point)
            }
        }
        interaction.cursorMoved(toViewPoint: point)
    }

    /// 触控板捏合缩放（锚点为光标）。
    public override func magnify(with event: NSEvent) {
        guard let interaction else {
            super.magnify(with: event)
            return
        }
        let point = viewPoint(from: event)
        if event.phase == .began {
            interaction.setInteracting(true)
        }
        let factor = max(0.01, 1 + Double(event.magnification))
        interaction.zoom(by: factor, anchorViewPoint: point)
        if event.phase == .ended || event.phase == .cancelled {
            interaction.setInteracting(false)
        }
        interaction.cursorMoved(toViewPoint: point)
    }

    /// 触控板两指旋转（NSEvent.rotation 逆时针为正，相机顺时针为正）。
    public override func rotate(with event: NSEvent) {
        guard let interaction else {
            super.rotate(with: event)
            return
        }
        let point = viewPoint(from: event)
        if event.phase == .began {
            interaction.setInteracting(true)
        }
        let clockwise = -Double(event.rotation) * .pi / 180
        interaction.rotate(byClockwiseRadians: clockwise, anchorViewPoint: point)
        if event.phase == .ended || event.phase == .cancelled {
            interaction.setInteracting(false)
        }
        interaction.cursorMoved(toViewPoint: point)
    }

    /// 智能缩放：双指双击放大 2 倍，Option 双击缩小一半（锚点为光标）。
    public override func smartMagnify(with event: NSEvent) {
        guard let interaction else {
            super.smartMagnify(with: event)
            return
        }
        let point = viewPoint(from: event)
        let factor = event.modifierFlags.contains(.option) ? 0.5 : 2.0
        interaction.zoom(by: factor, anchorViewPoint: point)
        interaction.cursorMoved(toViewPoint: point)
    }

    /// 键盘快捷键：+/- 缩放、方向键平移、0 重置视图、R 重置旋转。
    public override func keyDown(with event: NSEvent) {
        guard let interaction else {
            super.keyDown(with: event)
            return
        }
        if event.modifierFlags.contains(.command) || event.modifierFlags.contains(.control) {
            super.keyDown(with: event)
            return
        }
        let chars = event.charactersIgnoringModifiers ?? ""
        switch chars {
        case "+", "=":
            interaction.zoom(by: 1.25)
            return
        case "-", "_":
            interaction.zoom(by: 0.8)
            return
        case "0":
            interaction.resetView()
            return
        case "r", "R":
            interaction.resetRotation()
            return
        default:
            break
        }
        if let scalar = chars.unicodeScalars.first {
            switch scalar.value {
            case UInt32(NSUpArrowFunctionKey):
                interaction.pan(byViewDeltaX: 0, dy: 48)
                return
            case UInt32(NSDownArrowFunctionKey):
                interaction.pan(byViewDeltaX: 0, dy: -48)
                return
            case UInt32(NSLeftArrowFunctionKey):
                interaction.pan(byViewDeltaX: 48, dy: 0)
                return
            case UInt32(NSRightArrowFunctionKey):
                interaction.pan(byViewDeltaX: -48, dy: 0)
                return
            default:
                break
            }
        }
        super.keyDown(with: event)
    }

    // MARK: - 清屏颜色

    /// 设置清屏颜色（RGBA，各分量 0...1）。
    public func setClearColor(r: Double, g: Double, b: Double, a: Double) {
        clearColor = (r, g, b, a)
    }

    private func applyClearColor() {
        guard let renderer else { return }
        do {
            try renderer.setClearColor(
                r: clearColor.r,
                g: clearColor.g,
                b: clearColor.b,
                a: clearColor.a
            )
            resumeRendering()
            lastError = nil
        } catch {
            report(error)
        }
    }

    private func report(_ error: Error) {
        let message = "\(error)"
        lastError = message
        telemetry.report(error: message)
    }
}

/// SwiftUI 封装：把 `MapCanvasView` 嵌入应用壳内容区。
public struct MapCanvasRepresentable: NSViewRepresentable {
    private let telemetry: CanvasTelemetry
    private let interaction: MapInteractionController?

    public init(telemetry: CanvasTelemetry, interaction: MapInteractionController? = nil) {
        self.telemetry = telemetry
        self.interaction = interaction
    }

    public func makeNSView(context: Context) -> MapCanvasView {
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 640, height: 480))
        view.telemetry = telemetry
        view.interaction = interaction
        return view
    }

    public func updateNSView(_ nsView: MapCanvasView, context: Context) {
        if nsView.interaction !== interaction {
            nsView.interaction = interaction
        }
    }
}
