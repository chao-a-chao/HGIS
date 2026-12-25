import Foundation
import Testing
@testable import HGISKit

@Suite("地图交互与状态栏")
struct MapInteractionTests {
    private func approx(_ a: Double, _ b: Double, tolerance: Double = 1e-9) -> Bool {
        abs(a - b) <= tolerance
    }

    @Test("屏幕与世界换算往返、平移与旋转方向正确")
    func cameraTransforms() {
        let cam = MapCamera(
            centerX: 100,
            centerY: 200,
            scale: 2,
            rotation: 0,
            viewportWidth: 800,
            viewportHeight: 600
        )
        // 视口中心 ↔ 相机中心
        let centerWorld = cam.screenToWorld(MapScreenPoint(x: 400, y: 300))
        #expect(approx(centerWorld.x, 100) && approx(centerWorld.y, 200))
        // 世界点 → 屏幕（Y 轴向上为北，屏幕 Y 向下）
        let east = cam.worldToScreen(MapPoint(x: 150, y: 200))
        #expect(approx(east.x, 500) && approx(east.y, 300))
        let north = cam.worldToScreen(MapPoint(x: 100, y: 250))
        #expect(approx(north.x, 400) && approx(north.y, 200))
        // 任意点往返
        let p = MapPoint(x: 123.5, y: -45.25)
        let back = cam.screenToWorld(cam.worldToScreen(p))
        #expect(approx(back.x, p.x, tolerance: 1e-9) && approx(back.y, p.y, tolerance: 1e-9))

        // 顺时针 90°：北向东（屏幕右），东向南（屏幕下）
        let rotated = MapCamera(scale: 1, rotation: .pi / 2, viewportWidth: 200, viewportHeight: 200)
        let northRot = rotated.worldToScreen(MapPoint(x: 0, y: 10))
        #expect(approx(northRot.x, 110, tolerance: 1e-9) && approx(northRot.y, 100, tolerance: 1e-9))
        let eastRot = rotated.worldToScreen(MapPoint(x: 10, y: 0))
        #expect(approx(eastRot.x, 100, tolerance: 1e-9) && approx(eastRot.y, 110, tolerance: 1e-9))
        let round = rotated.screenToWorld(MapScreenPoint(x: 145, y: 67))
        let backRot = rotated.worldToScreen(round)
        #expect(approx(backRot.x, 145, tolerance: 1e-9) && approx(backRot.y, 67, tolerance: 1e-9))

        // 平移（无旋转）：内容拖动 (20, -10) 物理像素，中心反向移动
        let panned = cam.panning(byScreenDelta: MapScreenPoint(x: 20, y: -10))
        #expect(approx(panned.centerX, 90) && approx(panned.centerY, 195))
        // 原世界点 (100, 200) 随内容移动到屏幕 (420, 290)
        let moved = panned.worldToScreen(MapPoint(x: 100, y: 200))
        #expect(approx(moved.x, 420, tolerance: 1e-9) && approx(moved.y, 290, tolerance: 1e-9))
        // 非有限平移被忽略
        let ignored = cam.panning(byScreenDelta: MapScreenPoint(x: .nan, y: 0))
        #expect(ignored == cam)

        // 旋转 90° 下拖动屏幕右移：内容跟手（同一世界点屏幕位置右移 10）
        let rotPan = rotated.panning(byScreenDelta: MapScreenPoint(x: 10, y: 0))
        #expect(approx(rotPan.centerX, 0) && approx(rotPan.centerY, -10))
        let anchor = MapPoint(x: 0, y: 10)
        let before = rotated.worldToScreen(anchor)
        let after = rotPan.worldToScreen(anchor)
        #expect(approx(after.x - before.x, 10, tolerance: 1e-9))
        #expect(approx(after.y - before.y, 0, tolerance: 1e-9))
    }

    @Test("锚点缩放与锚点旋转保持锚点世界坐标不变，缩放有上下限")
    func anchoredZoomAndRotate() {
        let cam = MapCamera(scale: 1, viewportWidth: 400, viewportHeight: 300)
        let anchor = MapScreenPoint(x: 100, y: 100)
        let worldBefore = cam.screenToWorld(anchor)
        #expect(approx(worldBefore.x, -100) && approx(worldBefore.y, 50))

        let zoomed = cam.zooming(by: 2, anchor: anchor)
        #expect(approx(zoomed.scale, 2))
        let worldAfter = zoomed.screenToWorld(anchor)
        #expect(approx(worldAfter.x, worldBefore.x, tolerance: 1e-9))
        #expect(approx(worldAfter.y, worldBefore.y, tolerance: 1e-9))
        #expect(approx(zoomed.centerX, -50) && approx(zoomed.centerY, 25))
        // 默认锚点为视口中心：中心世界坐标不变
        let centerZoom = cam.zooming(by: 4)
        #expect(approx(centerZoom.scale, 4))
        #expect(approx(centerZoom.centerX, 0) && approx(centerZoom.centerY, 0))

        // 非法缩放因子忽略；超大/超小钳制
        #expect(cam.zooming(by: 0) == cam)
        #expect(cam.zooming(by: -2) == cam)
        #expect(cam.zooming(by: .nan) == cam)
        #expect(cam.zooming(by: 1e15).scale == MapCamera.scaleRange.upperBound)
        #expect(cam.zooming(by: 1e-15).scale == MapCamera.scaleRange.lowerBound)

        // 锚点旋转：锚点世界坐标不变，角度归一化
        let rotated = cam.rotating(byClockwise: .pi / 2, anchor: anchor)
        #expect(approx(rotated.rotation, .pi / 2))
        let worldRot = rotated.screenToWorld(anchor)
        #expect(approx(worldRot.x, worldBefore.x, tolerance: 1e-9))
        #expect(approx(worldRot.y, worldBefore.y, tolerance: 1e-9))
        // 绕中心旋转 90° 后中心不变
        let centerRot = cam.rotating(byClockwise: .pi / 2)
        #expect(approx(centerRot.centerX, 0) && approx(centerRot.centerY, 0))
        // 连续旋转归一化到 (-180°, 180°]
        let full = cam.rotating(byClockwise: 3 * .pi)
        #expect(approx(full.rotation, .pi, tolerance: 1e-9))
        #expect(cam.rotating(byClockwise: .nan) == cam)
        #expect(cam.rotating(byClockwise: 0) == cam)

        // 重置旋转/重置视图保留视口
        let resetRotation = rotated.resettingRotation()
        #expect(resetRotation.rotation == 0)
        #expect(approx(resetRotation.scale, 1))
        #expect(resetRotation.centerX == rotated.centerX)
        let reset = rotated.zooming(by: 2).reset()
        #expect(reset.centerX == 0 && reset.centerY == 0 && reset.scale == 1 && reset.rotation == 0)
        #expect(reset.viewportWidth == 400 && reset.viewportHeight == 300)
    }

    @Test("状态栏格式化：CRS、坐标、比例尺、图形比例尺与旋转角")
    func statusFormatting() {
        // EPSG 解析与 CRS 文案
        #expect(MapStatusModel.epsgCode("EPSG:4326") == 4326)
        #expect(MapStatusModel.epsgCode("urn:ogc:def:crs:EPSG::4490") == 4490)
        #expect(MapStatusModel.epsgCode("epsg:32650") == 32650)
        #expect(MapStatusModel.epsgCode("WGS 84") == nil)
        #expect(MapStatusModel.epsgCode(nil) == nil)
        #expect(MapStatusModel.crsLabel(nil) == "未设置")
        #expect(MapStatusModel.crsLabel("  ") == "未设置")
        #expect(MapStatusModel.crsLabel("EPSG:4326") == "EPSG:4326")
        #expect(MapStatusModel.crsLabel("urn:ogc:def:crs:EPSG::4490") == "EPSG:4490")
        #expect(MapStatusModel.crsLabel("CUSTOM_CRS") == "CUSTOM_CRS")
        #expect(MapStatusModel.isGeographic("EPSG:4326"))
        #expect(MapStatusModel.isGeographic("EPSG:4490"))
        #expect(MapStatusModel.isGeographic("CRS84"))
        #expect(!MapStatusModel.isGeographic("EPSG:32650"))
        #expect(!MapStatusModel.isGeographic(nil))

        // 坐标：地理 6 位小数带度，投影 2 位小数，未设置 4 位小数
        let world = MapPoint(x: 116.4, y: 39.9)
        #expect(MapStatusModel.coordinateText(world: world, crs: "EPSG:4326") == "X 116.400000°  Y 39.900000°")
        #expect(MapStatusModel.coordinateText(world: MapPoint(x: 500000, y: 4400000), crs: "EPSG:32650") == "X 500000.00  Y 4400000.00")
        #expect(MapStatusModel.coordinateText(world: world, crs: nil) == "X 116.4000  Y 39.9000")
        #expect(MapStatusModel.coordinateText(world: MapPoint(x: .nan, y: 0), crs: "EPSG:4326") == "—")

        // 千分位分组
        #expect(MapStatusModel.groupedInteger(0) == "0")
        #expect(MapStatusModel.groupedInteger(1234) == "1,234")
        #expect(MapStatusModel.groupedInteger(50000) == "50,000")
        #expect(MapStatusModel.groupedInteger(1234567) == "1,234,567")
        #expect(MapStatusModel.groupedInteger(-5) == "0")
        #expect(MapStatusModel.groupedInteger(.nan) == "0")

        // 比例尺分母：投影 CRS 按米、96 DPI
        let denom = MapStatusModel.scaleDenominator(scale: 1, crs: "EPSG:32650") ?? 0
        #expect(approx(denom, 96 / 0.0254, tolerance: 1e-6))
        #expect(MapStatusModel.scaleRatioText(scale: 1, crs: "EPSG:32650") == "1:3,780")
        #expect(MapStatusModel.scaleRatioText(scale: 2, crs: "EPSG:32650") == "1:1,890")
        #expect(MapStatusModel.scaleRatioText(scale: 0, crs: "EPSG:32650") == nil)
        #expect(MapStatusModel.scaleRatioText(scale: 1, crs: nil) == nil)
        let geoDenom = MapStatusModel.scaleDenominator(scale: 1, crs: "EPSG:4326", centerY: 0) ?? 0
        #expect(geoDenom > 400_000_000)
        let geoHighLat = MapStatusModel.scaleDenominator(scale: 1, crs: "EPSG:4326", centerY: 60) ?? 0
        #expect(geoHighLat < geoDenom, "高纬度每度经距变短，比例尺分母变小")
        #expect(geoHighLat > 0)
        // 极点附近仍返回有限正值
        let pole = MapStatusModel.scaleDenominator(scale: 1, crs: "EPSG:4326", centerY: 90) ?? 0
        #expect(pole.isFinite && pole > 0)

        // 图形比例尺：1 像素 1 米、目标 80 点 → 50 m / 50 点
        let bar = MapStatusModel.scaleBar(scale: 1, crs: "EPSG:32650", targetPoints: 80)
        #expect(bar == MapScaleBar(points: 50, label: "50 m"))
        // 1 像素 100 米 → 5 km / 50 点
        let wide = MapStatusModel.scaleBar(scale: 0.01, crs: "EPSG:32650", targetPoints: 80)
        #expect(wide == MapScaleBar(points: 50, label: "5 km"))
        #expect(MapStatusModel.scaleBar(scale: 1, crs: nil) == nil)
        #expect(MapStatusModel.scaleBar(scale: 0, crs: "EPSG:32650") == nil)
        #expect(MapStatusModel.scaleBar(scale: 1, crs: "EPSG:32650", targetPoints: 0) == nil)

        // 旋转角文案
        #expect(MapStatusModel.rotationText(radians: 0) == "0°")
        #expect(MapStatusModel.rotationText(radians: .pi / 2) == "90.0°")
        #expect(MapStatusModel.rotationText(radians: -.pi / 2) == "-90.0°")
        #expect(MapStatusModel.rotationText(radians: .pi) == "180.0°")
        #expect(MapStatusModel.rotationText(radians: 3 * .pi / 2) == "-90.0°")
    }

    @MainActor
    @Test("控制器经命令总线提交相机、同步视口、更新光标坐标且不污染撤销栈")
    func controllerCommitsThroughEngine() throws {
        let store = try EngineStore(throttle: .zero)
        try store.execute("layer.add", params: ["name": "道路"])
        #expect(store.history.undoDepth == 1)

        let interaction = MapInteractionController(store: store)
        // 视口同步：400×300 点 @2x → 800×600 物理像素，首次写入 view.set
        interaction.updateViewport(widthPoints: 400, heightPoints: 300, scaleFactor: 2.0)
        #expect(interaction.scaleFactor == 2.0)
        #expect(store.view.viewportWidth == 800)
        #expect(store.view.viewportHeight == 600)
        #expect(store.history.undoDepth == 1, "view.set 不进入撤销栈")
        // 重复同步相同视口不产生额外变化
        let passesBefore = store.projectionPasses
        interaction.updateViewport(widthPoints: 400, heightPoints: 300, scaleFactor: 2.0)
        #expect(store.projectionPasses == passesBefore)

        // 光标在视口中心（视图点 200,150）→ 世界 (0,0)
        interaction.cursorMoved(toViewPoint: MapPoint(x: 200, y: 150))
        let centerWorld = try #require(interaction.cursorWorld)
        #expect(approx(centerWorld.x, 0) && approx(centerWorld.y, 0))
        // 视图点 (300,225) 距中心 (100,75) 点 = 物理 (200,150) → 世界 (200,-150)（scale=1）
        interaction.cursorMoved(toViewPoint: MapPoint(x: 300, y: 225))
        let corner = try #require(interaction.cursorWorld)
        #expect(approx(corner.x, 200) && approx(corner.y, -150))

        // 平移内容右移 10 点（20 物理像素）：centerX = -20；光标处坐标随之更新
        interaction.cursorMoved(toViewPoint: MapPoint(x: 200, y: 150))
        interaction.pan(byViewDeltaX: 10, dy: 0)
        #expect(approx(store.view.centerX, -20))
        #expect(approx(store.view.centerY, 0))
        let afterPan = try #require(interaction.cursorWorld)
        #expect(approx(afterPan.x, -20) && approx(afterPan.y, 0))
        #expect(store.history.undoDepth == 1)

        // 以视口中心为锚点放大 2 倍：中心不变、缩放 2
        interaction.zoom(by: 2.0)
        #expect(approx(store.view.scale, 2))
        #expect(approx(store.view.centerX, -20))
        // 以右边缘中心（视图点 400,150 = 物理 800,300）为锚点缩小 0.5：
        // 锚点世界坐标 = -20 + 400/2 = 180；新 scale=1 → 新中心 = 180 - 400 = -220
        let anchorView = MapPoint(x: 400, y: 150)
        interaction.cursorMoved(toViewPoint: anchorView)
        let worldAtAnchor = try #require(interaction.cursorWorld)
        #expect(approx(worldAtAnchor.x, 180))
        interaction.zoom(by: 0.5, anchorViewPoint: anchorView)
        #expect(approx(store.view.scale, 1))
        #expect(approx(store.view.centerX, -220))
        let anchoredAfter = try #require(interaction.cursorWorld)
        #expect(approx(anchoredAfter.x, worldAtAnchor.x) && approx(anchoredAfter.y, worldAtAnchor.y))

        // 旋转 90°（绕中心）：中心/缩放不变，旋转角更新
        interaction.rotate(byClockwiseRadians: .pi / 2)
        #expect(approx(store.view.rotation, .pi / 2))
        #expect(approx(store.view.centerX, -220))
        #expect(store.history.undoDepth == 1)

        // 重置旋转、重置视图
        interaction.resetRotation()
        #expect(store.view.rotation == 0)
        interaction.resetView()
        #expect(store.view.centerX == 0 && store.view.centerY == 0)
        #expect(store.view.scale == 1 && store.view.rotation == 0)
        #expect(store.view.viewportWidth == 800 && store.view.viewportHeight == 600)
        #expect(store.history.undoDepth == 1)

        // 非法输入不改变视图
        let before = store.view
        interaction.pan(byViewDeltaX: .nan, dy: 0)
        interaction.zoom(by: 0)
        interaction.rotate(byClockwiseRadians: .infinity)
        #expect(store.view == before)

        // 光标离开画布清空坐标
        interaction.cursorMoved(toViewPoint: MapPoint(x: 10, y: 10))
        #expect(interaction.cursorWorld != nil)
        interaction.cursorExited()
        #expect(interaction.cursorWorld == nil)

        // 撤销仍只回退到添加图层之前；设置视图不产生历史
        let undone = try store.undo()
        #expect(undone?.label == "添加图层")
        #expect(store.layers.isEmpty)
        #expect(store.history.undoDepth == 0)
    }
}