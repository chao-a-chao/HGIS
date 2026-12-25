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

    @Test("按需渲染空闲跳过、请求重绘与连续模式")
    func renderCanvasOnDemandSkipsIdleFrames() throws {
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
        // 创建后首帧标脏：按需渲染执行一次
        #expect(try canvas.needsFrame())
        let first = try #require(try canvas.renderIfNeeded())
        #expect(first.frameIndex == 1)
        #expect(first.framesPresented == 1)
        #expect(try !canvas.needsFrame())
        // 空闲：跳过（返回 nil，不获取表面、不呈现）
        #expect(try canvas.renderIfNeeded() == nil)
        #expect(try canvas.renderIfNeeded() == nil)
        let idleHud = try canvas.hud()
        #expect(idleHud.mode == "按需")
        #expect(idleHud.idle)
        #expect(idleHud.framesRendered == 1)
        #expect(idleHud.framesSkipped >= 2)
        #expect(idleHud.framesPresented == 1)
        #expect(idleHud.degrade == "正常")
        #expect(idleHud.vramBudgetBytes == 256 * 1024 * 1024)
        #expect(idleHud.vramTotalBytes >= 0)
        #expect(idleHud.text.contains("FPS:"))
        #expect(idleHud.text.contains("批次:"))
        #expect(idleHud.text.contains("显存:"))
        #expect(idleHud.text.contains("模式: 按需 · 空闲"))
        // 显式请求重绘：再渲染一帧
        try canvas.requestRedraw()
        #expect(try canvas.needsFrame())
        let second = try #require(try canvas.renderIfNeeded())
        #expect(second.frameIndex == 2)
        #expect(second.framesPresented == 2)
        let redrawHud = try canvas.hud()
        #expect(redrawHud.framesRendered == 2)
        #expect(redrawHud.text.contains("重绘原因: 显式"))
        // 连续模式：每帧都渲染
        try canvas.setRenderMode(mode: .continuous)
        let continuous = try #require(try canvas.renderIfNeeded())
        #expect(continuous.frameIndex == 3)
        let next = try #require(try canvas.renderIfNeeded())
        #expect(next.frameIndex == 4)
        let continuousHud = try canvas.hud()
        #expect(continuousHud.mode == "连续")
        #expect(!continuousHud.idle)
        #expect(continuousHud.framesRendered == 4)
        #expect(continuousHud.framesSkipped == idleHud.framesSkipped)
        #expect(continuousHud.text.contains("模式: 连续"))
        // 切回按需：切换标脏一次，之后恢复空闲
        try canvas.setRenderMode(mode: .onDemand)
        let switched = try #require(try canvas.renderIfNeeded())
        #expect(switched.frameIndex == 5)
        #expect(try canvas.renderIfNeeded() == nil)
        #expect(try canvas.hud().framesSkipped > continuousHud.framesSkipped)
    }

    @MainActor
    @Test("遥测保存 HUD 快照并默认显示叠加层")
    func telemetryStoresHudSnapshot() throws {
        let telemetry = CanvasTelemetry()
        #expect(telemetry.showHUD)
        #expect(telemetry.hud == nil)
        #expect(telemetry.hudText.isEmpty)
        let layer = CAMetalLayer()
        layer.frame = CGRect(x: 0, y: 0, width: 80, height: 60)
        let handle = UInt64(UInt(bitPattern: Unmanaged.passUnretained(layer).toOpaque()))
        let canvas = try RenderCanvas(
            layerHandle: handle,
            widthPoints: 80,
            heightPoints: 60,
            scaleFactor: 1.0
        )
        _ = try canvas.renderIfNeeded()
        let hud = try canvas.hud()
        telemetry.update(hud: hud)
        #expect(telemetry.hud == hud)
        #expect(telemetry.hudText == hud.text)
        #expect(telemetry.hud?.mode == "按需")
        telemetry.showHUD = false
        #expect(!telemetry.showHUD)
    }

    @MainActor
    @Test("画布视图按需渲染空闲暂停显示链接并可恢复")
    func canvasViewSuspendsWhenIdleAndResumesOnRedraw() throws {
        _ = NSApplication.shared
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 150),
            styleMask: [.titled, .resizable],
            backing: .buffered,
            defer: false
        )
        let view = MapCanvasView(frame: NSRect(x: 0, y: 0, width: 200, height: 150))
        window.contentView = view
        view.frame = NSRect(x: 0, y: 0, width: 200, height: 150)
        view.layoutSubtreeIfNeeded()
        #expect(view.renderer != nil)
        #expect(view.renderMode == .onDemand)
        #expect(!view.isIdleSuspended)
        // 首帧（创建时标脏）按需渲染
        let first = view.renderIfNeededFrame()
        #expect(first != nil)
        #expect(first?.framesPresented == 1)
        // 连续空闲 3 帧后暂停显示链接
        #expect(view.renderIfNeededFrame() == nil)
        #expect(view.renderIfNeededFrame() == nil)
        #expect(!view.isIdleSuspended)
        #expect(view.renderIfNeededFrame() == nil)
        #expect(view.isIdleSuspended)
        // 挂起时刷新 HUD 遥测
        #expect(view.telemetry.hud != nil)
        #expect(view.telemetry.hud?.mode == "按需")
        #expect(view.telemetry.hudText.contains("FPS:"))
        // 显式请求重绘：恢复并渲染
        view.requestRedraw()
        #expect(!view.isIdleSuspended)
        let redrawn = view.renderIfNeededFrame()
        #expect(redrawn != nil)
        #expect(redrawn?.framesPresented == 2)
        // 连续模式：空闲也不暂停，每帧渲染
        view.setRenderMode(.continuous)
        for _ in 0..<4 {
            #expect(view.renderIfNeededFrame() != nil)
        }
        #expect(!view.isIdleSuspended)
        // 切回按需并空闲：再次暂停
        view.setRenderMode(.onDemand)
        #expect(view.renderIfNeededFrame() != nil)
        #expect(view.renderIfNeededFrame() == nil)
        #expect(view.renderIfNeededFrame() == nil)
        #expect(view.renderIfNeededFrame() == nil)
        #expect(view.isIdleSuspended)
        window.orderOut(nil)
        window.contentView = nil
        #expect(view.renderer == nil)
    }
}
