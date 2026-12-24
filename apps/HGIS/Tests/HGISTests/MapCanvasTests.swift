import AppKit
import HGISFFI
import HGISKit
import QuartzCore
import Testing

@Suite("画布与 DPI")
struct MapCanvasTests {
    @Test("物理像素尺寸按 Retina 缩放因子换算")
    func physicalSizeRetina() throws {
        let retina = try canvasPhysicalSize(widthPoints: 800, heightPoints: 600, scaleFactor: 2.0)
        #expect(retina.width == 1600)
        #expect(retina.height == 1200)
        let standard = try canvasPhysicalSize(widthPoints: 800, heightPoints: 600, scaleFactor: 1.0)
        #expect(standard.width == 800)
        #expect(standard.height == 600)
        let fractional = try canvasPhysicalSize(widthPoints: 101, heightPoints: 50.5, scaleFactor: 1.5)
        #expect(fractional.width == 152)
        #expect(fractional.height == 76)
        // 零尺寸钳制为 1 像素，避免表面配置失败
        let zero = try canvasPhysicalSize(widthPoints: 0, heightPoints: 0, scaleFactor: 2.0)
        #expect(zero.width == 1)
        #expect(zero.height == 1)
    }

    @Test("非法尺寸与缩放因子映射为 FfiError.InvalidInput")
    func physicalSizeRejectsInvalidInput() {
        #expect(throws: FfiError.self) {
            _ = try canvasPhysicalSize(widthPoints: -1, heightPoints: 100, scaleFactor: 1.0)
        }
        #expect(throws: FfiError.self) {
            _ = try canvasPhysicalSize(widthPoints: 100, heightPoints: 100, scaleFactor: 0.0)
        }
        #expect(throws: FfiError.self) {
            _ = try canvasPhysicalSize(widthPoints: .nan, heightPoints: 100, scaleFactor: 1.0)
        }
    }

    @MainActor
    @Test("画布视图以 CAMetalLayer 为后备层并默认不透明")
    func canvasViewUsesMetalLayer() {
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 320, height: 200))
        #expect(view.wantsLayer)
        #expect(view.layer is CAMetalLayer)
        #expect(view.metalLayer != nil)
        #expect(view.isOpaque)
        #expect(view.acceptsFirstResponder)
        #expect(view.metalLayer?.isOpaque == true)
        #expect(view.metalLayer?.framebufferOnly == true)
        #expect(view.clearColor.a == 1.0)
        #expect(view.canvasInfo == nil)
        #expect(view.renderer == nil)
        #expect(view.hasValidSize)
    }

    @MainActor
    @Test("清屏颜色修改在无渲染器时安全缓存")
    func canvasViewClearColorWithoutRenderer() {
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 100, height: 80))
        view.setClearColor(r: 0.2, g: 0.4, b: 0.6, a: 1.0)
        #expect(view.clearColor.r == 0.2)
        #expect(view.clearColor.g == 0.4)
        #expect(view.clearColor.b == 0.6)
        #expect(view.lastError == nil)
        #expect(view.renderFrame() == nil)
    }

    @MainActor
    @Test("遥测初始状态与错误上报")
    func telemetryStartsIdle() {
        let telemetry = CanvasTelemetry()
        #expect(!telemetry.isRendering)
        #expect(telemetry.averageFPS == 0)
        #expect(telemetry.width == 0)
        #expect(telemetry.errorMessage == nil)
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 10, height: 10))
        view.telemetry = telemetry
        #expect(view.telemetry === telemetry)
    }

    @Test("空句柄会被拒绝")
    func nullLayerHandleRejected() {
        #expect(throws: FfiError.self) {
            _ = try RenderCanvas(layerHandle: 0, widthPoints: 100, heightPoints: 100, scaleFactor: 1.0)
        }
    }

    @Test("由 CAMetalLayer 初始化 wgpu 画布并读取表面信息")
    func renderCanvasInitializesFromLayer() throws {
        let layer = CAMetalLayer()
        layer.frame = CGRect(x: 0, y: 0, width: 320, height: 200)
        layer.contentsScale = 2.0
        let handle = UInt64(UInt(bitPattern: Unmanaged.passUnretained(layer).toOpaque()))
        let canvas = try RenderCanvas(
            layerHandle: handle,
            widthPoints: 320,
            heightPoints: 200,
            scaleFactor: 2.0
        )
        let info = try canvas.info()
        #expect(info.backend == "Metal")
        #expect(info.width == 640)
        #expect(info.height == 400)
        #expect(info.scaleFactor == 2.0)
        #expect(info.format.contains("Srgb"))
        #expect(info.presentMode == "Fifo")
        #expect(info.maxTextureDimension2d >= 4096)
        #expect(!info.adapter.isEmpty)

        // 尺寸/DPI 变化更新表面配置
        let resized = try canvas.resize(widthPoints: 400, heightPoints: 300, scaleFactor: 2.0)
        #expect(resized.width == 800)
        #expect(resized.height == 600)
        #expect(resized.scaleFactor == 2.0)
        let scaled = try canvas.resize(widthPoints: 400, heightPoints: 300, scaleFactor: 1.0)
        #expect(scaled.width == 400)
        #expect(scaled.height == 300)
        #expect(scaled.scaleFactor == 1.0)

        // 清屏颜色校验
        try canvas.setClearColor(r: 0.1, g: 0.2, b: 0.3, a: 1.0)
        #expect(throws: FfiError.self) {
            try canvas.setClearColor(r: 1.5, g: 0.0, b: 0.0, a: 1.0)
        }
        let stats = try canvas.stats()
        #expect(stats.frameIndex == 0)
        #expect(stats.width == 400)
        #expect(stats.height == 300)
    }

    @Test("离屏 CAMetalLayer 可清屏呈现首帧并累积帧统计")
    func renderCanvasPresentsFrames() throws {
        let layer = CAMetalLayer()
        layer.frame = CGRect(x: 0, y: 0, width: 160, height: 120)
        layer.contentsScale = 2.0
        let handle = UInt64(UInt(bitPattern: Unmanaged.passUnretained(layer).toOpaque()))
        let canvas = try RenderCanvas(
            layerHandle: handle,
            widthPoints: 160,
            heightPoints: 120,
            scaleFactor: 2.0
        )
        let first = try canvas.renderFrame()
        #expect(first.frameIndex == 1)
        #expect(first.framesPresented == 1)
        #expect(first.width == 320)
        #expect(first.height == 240)
        #expect(first.scaleFactor == 2.0)
        #expect(first.averageFps == 0)
        let second = try canvas.renderFrame()
        #expect(second.frameIndex == 2)
        #expect(second.framesPresented == 2)
        #expect(second.frameTimeMs >= 0)
        let third = try canvas.renderFrame()
        #expect(third.frameIndex == 3)
        #expect(third.framesPresented == 3)
    }

    @MainActor
    @Test("窗口缩放触发表面重配并连续呈现首帧")
    func canvasViewRendersAndResizesInWindow() throws {
        _ = NSApplication.shared
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 320, height: 240),
            styleMask: [.titled, .resizable],
            backing: .buffered,
            defer: false
        )
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 320, height: 240))
        window.contentView = view
        view.frame = NSRect(x: 0, y: 0, width: 320, height: 240)
        view.layoutSubtreeIfNeeded()
        #expect(view.window === window)
        #expect(view.renderer != nil)
        #expect(view.canvasInfo != nil)
        let first = view.renderFrame()
        #expect(first != nil)
        #expect(first?.framesPresented == 1)
        #expect(first?.frameIndex == 1)

        // 放大窗口：表面按新尺寸重配并继续呈现
        window.setContentSize(NSSize(width: 640, height: 420))
        view.frame = NSRect(x: 0, y: 0, width: 640, height: 420)
        view.layoutSubtreeIfNeeded()
        let resized = view.canvasInfo
        #expect(resized != nil)
        let scale = Double(resized?.scaleFactor ?? 1.0)
        #expect(resized?.width == UInt32((640.0 * scale).rounded()))
        #expect(resized?.height == UInt32((420.0 * scale).rounded()))
        let second = view.renderFrame()
        #expect(second != nil)
        #expect(second?.framesPresented == 2)
        #expect((second?.sizeReconfigures ?? 0) >= 1)

        // 缩小回较小尺寸：继续呈现无崩溃
        window.setContentSize(NSSize(width: 200, height: 150))
        view.frame = NSRect(x: 0, y: 0, width: 200, height: 150)
        view.layoutSubtreeIfNeeded()
        let third = view.renderFrame()
        #expect(third != nil)
        #expect(third?.framesPresented == 3)

        // 收紧后的视图尺寸与遥测同步（每 6 帧刷新，手动强制一次）
        let closeStats = try #require(try view.renderer?.stats())
        #expect(closeStats.width == UInt32((200.0 * scale).rounded()))
        #expect(closeStats.height == UInt32((150.0 * scale).rounded()))

        window.orderOut(nil)
        window.contentView = nil
        #expect(view.renderer == nil)
    }
}
