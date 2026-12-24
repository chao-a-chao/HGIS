import AppKit
import Combine
import HGISFFI
import QuartzCore
import SwiftUI

/// 画布遥测（状态栏显示；仅主线程更新）。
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

    func report(error: String) {
        errorMessage = error
    }
}

/// 地图画布视图：NSView 托管 `CAMetalLayer`，由 Rust/wgpu 创建并配置表面、清屏呈现。
///
/// - Retina：`CAMetalLayer.contentsScale` 跟随窗口 `backingScaleFactor`，物理像素尺寸按
///   `round(points × scale)` 传给 Rust；表面按物理像素配置；
/// - 窗口缩放：`setFrameSize` / `layout` / `viewDidChangeBackingProperties` 同步调用 Rust `resize`，
///   物理尺寸变化时重建交换链；表面过期由 Rust 自动重配并重试；
/// - 帧循环：`CADisplayLink`（主线程 RunLoop common 模式）逐帧调用 `renderFrame`，每 6 帧刷新一次遥测
///   （约 10Hz），避免高频刷新 SwiftUI 状态。
@MainActor
public final class MapCanvasView: NSView {
    /// 遥测对象（由外层 SwiftUI 注入，缺省自建）。
    public var telemetry = CanvasTelemetry()

    /// 清屏颜色（RGBA，0...1）。
    public var clearColor: (r: Double, g: Double, b: Double, a: Double) = (0.075, 0.11, 0.16, 1.0) {
        didSet { applyClearColor() }
    }

    /// Rust 画布对象（未挂载窗口或尺寸为 0 时为空）。
    public private(set) var renderer: RenderCanvas?
    /// 最近一次成功读取的表面/设备信息。
    public private(set) var canvasInfo: CanvasInfo?
    /// 最近一次错误描述（渲染/尺寸/初始化失败）。
    public private(set) var lastError: String?

    private var frameLink: CADisplayLink?
    private var statsCounter = 0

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
        }
        super.viewWillMove(toWindow: newWindow)
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window != nil {
            createRendererIfNeeded()
            startDisplayLink()
        } else {
            stopDisplayLink()
            renderer = nil
        }
    }

    public override func viewDidHide() {
        super.viewDidHide()
        stopDisplayLink()
    }

    public override func viewDidUnhide() {
        super.viewDidUnhide()
        if window != nil {
            syncSurfaceSize()
            startDisplayLink()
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
            renderer = canvas
            let info = try canvas.info()
            canvasInfo = info
            telemetry.update(info: info, stats: nil)
            lastError = nil
        } catch {
            report(error)
        }
    }

    private func syncSurfaceSize() {
        guard window != nil else { return }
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
        } catch {
            report(error)
        }
    }

    // MARK: - 渲染循环

    private func startDisplayLink() {
        guard frameLink == nil else { return }
        let link = displayLink(target: self, selector: #selector(handleDisplayLink(_:)))
        link.add(to: .main, forMode: .common)
        frameLink = link
    }

    private func stopDisplayLink() {
        frameLink?.invalidate()
        frameLink = nil
    }

    @objc private func handleDisplayLink(_ link: CADisplayLink) {
        _ = renderFrame()
    }

    /// 呈现一帧并返回统计（可由显示链接自动调用，也可由测试/手动调用）。
    @discardableResult
    public func renderFrame() -> CanvasFrameStats? {
        guard let renderer else { return nil }
        do {
            let stats = try renderer.renderFrame()
            statsCounter += 1
            if statsCounter == 1 || statsCounter % 6 == 0 {
                let info = try renderer.info()
                canvasInfo = info
                telemetry.update(info: info, stats: stats)
            }
            lastError = nil
            return stats
        } catch {
            report(error)
            return nil
        }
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

    public init(telemetry: CanvasTelemetry) {
        self.telemetry = telemetry
    }

    public func makeNSView(context: Context) -> MapCanvasView {
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 640, height: 480))
        view.telemetry = telemetry
        return view
    }

    public func updateNSView(_ nsView: MapCanvasView, context: Context) {
        // 遥测对象在 makeNSView 时已绑定；尺寸与 DPI 由视图自身监听。
    }
}
