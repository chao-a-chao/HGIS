import AppKit
import Foundation
import Observation
import SwiftUI

/// 地图坐标点（地图单位，X 向东、Y 向北）。
public struct MapPoint: Equatable, Hashable, Sendable {
    public var x: Double
    public var y: Double

    public init(x: Double, y: Double) {
        self.x = x
        self.y = y
    }
}

/// 屏幕坐标点（视图点，原点左上角、Y 向下；物理像素坐标由调用方乘以缩放因子得到）。
public struct MapScreenPoint: Equatable, Sendable {
    public var x: Double
    public var y: Double

    public init(x: Double, y: Double) {
        self.x = x
        self.y = y
    }
}

/// 地图相机纯逻辑：与引擎 `ViewState` 一一对应，提供平移/锚点缩放/锚点旋转与屏幕↔世界换算。
///
/// 约定（与引擎 `ViewState` 一致）：
/// - `centerX/centerY`：视口中心的地图坐标；
/// - `scale`：每地图单位对应的屏幕物理像素数（> 0）；
/// - `rotation`：地图顺时针旋转角（弧度，屏幕 Y 向下）；
/// - `viewportWidth/viewportHeight`：视口物理像素尺寸。
public struct MapCamera: Equatable, Sendable {
    public var centerX: Double
    public var centerY: Double
    public var scale: Double
    public var rotation: Double
    public var viewportWidth: Double
    public var viewportHeight: Double

    /// 缩放安全范围（覆盖经纬度与投影单位两种量级）。
    public static let scaleRange: ClosedRange<Double> = 1e-9...1e9

    public init(
        centerX: Double = 0,
        centerY: Double = 0,
        scale: Double = 1,
        rotation: Double = 0,
        viewportWidth: Double = 0,
        viewportHeight: Double = 0
    ) {
        self.centerX = centerX
        self.centerY = centerY
        self.scale = Self.clampScale(scale)
        self.rotation = Self.normalizeAngle(rotation)
        self.viewportWidth = max(0, viewportWidth)
        self.viewportHeight = max(0, viewportHeight)
    }

    /// 从引擎视图投影构造相机。
    public init(_ view: EngineView) {
        self.init(
            centerX: view.centerX,
            centerY: view.centerY,
            scale: view.scale,
            rotation: view.rotation,
            viewportWidth: view.viewportWidth,
            viewportHeight: view.viewportHeight
        )
    }

    /// 视口中心的物理像素坐标。
    public var viewportCenter: MapScreenPoint {
        MapScreenPoint(x: viewportWidth / 2, y: viewportHeight / 2)
    }

    /// 更新视口尺寸（保持相机中心/缩放/旋转）。
    public func withViewport(width: Double, height: Double) -> MapCamera {
        var copy = self
        copy.viewportWidth = max(0, width)
        copy.viewportHeight = max(0, height)
        return copy
    }

    public static func clampScale(_ value: Double) -> Double {
        guard value.isFinite else { return scaleRange.lowerBound }
        return min(max(value, scaleRange.lowerBound), scaleRange.upperBound)
    }

    /// 归一化角度到 (-π, π]。
    public static func normalizeAngle(_ radians: Double) -> Double {
        guard radians.isFinite else { return 0 }
        let twoPi = 2 * Double.pi
        var value = radians.truncatingRemainder(dividingBy: twoPi)
        if value <= -Double.pi { value += twoPi }
        if value > Double.pi { value -= twoPi }
        return value
    }

    /// 顺时针旋转角为 `angle` 时，把屏幕相对向量（X 右、Y 下）逆旋转为未旋转屏幕向量。
    private static func unrotatedScreen(_ vector: MapScreenPoint, angle: Double) -> MapScreenPoint {
        let c = cos(angle)
        let s = sin(angle)
        return MapScreenPoint(
            x: vector.x * c + vector.y * s,
            y: -vector.x * s + vector.y * c
        )
    }

    /// 未旋转屏幕向量 → 顺时针旋转后的屏幕向量（X 右、Y 下）。
    private static func rotatedScreen(_ vector: MapScreenPoint, angle: Double) -> MapScreenPoint {
        let c = cos(angle)
        let s = sin(angle)
        return MapScreenPoint(
            x: vector.x * c - vector.y * s,
            y: vector.x * s + vector.y * c
        )
    }

    /// 屏幕相对中心点（物理像素，X 右 Y 下）→ 世界相对中心点（地图单位）。
    private static func worldOffset(fromScreenRel rel: MapScreenPoint, scale: Double, rotation: Double) -> MapPoint {
        let unrotated = unrotatedScreen(rel, angle: rotation)
        return MapPoint(x: unrotated.x / scale, y: -unrotated.y / scale)
    }

    /// 世界相对中心点 → 屏幕相对中心点（物理像素，X 右 Y 下）。
    private static func screenOffset(fromWorldOffset offset: MapPoint, scale: Double, rotation: Double) -> MapScreenPoint {
        let base = MapScreenPoint(x: offset.x * scale, y: -offset.y * scale)
        return rotatedScreen(base, angle: rotation)
    }

    /// 屏幕物理像素坐标 → 地图坐标。
    public func screenToWorld(_ point: MapScreenPoint) -> MapPoint {
        let rel = MapScreenPoint(x: point.x - viewportWidth / 2, y: point.y - viewportHeight / 2)
        let offset = Self.worldOffset(fromScreenRel: rel, scale: scale, rotation: rotation)
        return MapPoint(x: centerX + offset.x, y: centerY + offset.y)
    }

    /// 地图坐标 → 屏幕物理像素坐标。
    public func worldToScreen(_ point: MapPoint) -> MapScreenPoint {
        let offset = Self.screenOffset(
            fromWorldOffset: MapPoint(x: point.x - centerX, y: point.y - centerY),
            scale: scale,
            rotation: rotation
        )
        return MapScreenPoint(x: viewportWidth / 2 + offset.x, y: viewportHeight / 2 + offset.y)
    }

    /// 平移：`delta` 为内容在屏幕上的位移（物理像素，X 右 Y 下）；内容跟手。
    public func panning(byScreenDelta delta: MapScreenPoint) -> MapCamera {
        guard delta.x.isFinite, delta.y.isFinite else { return self }
        let offset = Self.worldOffset(fromScreenRel: delta, scale: scale, rotation: rotation)
        var next = self
        next.centerX -= offset.x
        next.centerY -= offset.y
        return next
    }

    /// 以屏幕锚点缩放（锚点下的地图点保持不动）；`factor > 1` 放大。
    public func zooming(by factor: Double, anchor: MapScreenPoint? = nil) -> MapCamera {
        guard factor.isFinite, factor > 0 else { return self }
        let target = anchor ?? viewportCenter
        guard target.x.isFinite, target.y.isFinite else { return self }
        let worldAnchor = screenToWorld(target)
        var next = self
        next.scale = Self.clampScale(scale * factor)
        let rel = MapScreenPoint(x: target.x - viewportWidth / 2, y: target.y - viewportHeight / 2)
        let offset = Self.worldOffset(fromScreenRel: rel, scale: next.scale, rotation: next.rotation)
        next.centerX = worldAnchor.x - offset.x
        next.centerY = worldAnchor.y - offset.y
        return next
    }

    /// 以屏幕锚点顺时针旋转（锚点下的地图点保持不动）。
    public func rotating(byClockwise delta: Double, anchor: MapScreenPoint? = nil) -> MapCamera {
        guard delta.isFinite, delta != 0 else { return self }
        let target = anchor ?? viewportCenter
        guard target.x.isFinite, target.y.isFinite else { return self }
        let worldAnchor = screenToWorld(target)
        var next = self
        next.rotation = Self.normalizeAngle(rotation + delta)
        let rel = MapScreenPoint(x: target.x - viewportWidth / 2, y: target.y - viewportHeight / 2)
        let offset = Self.worldOffset(fromScreenRel: rel, scale: next.scale, rotation: next.rotation)
        next.centerX = worldAnchor.x - offset.x
        next.centerY = worldAnchor.y - offset.y
        return next
    }

    /// 重置旋转为 0（保持中心点对应的地图坐标与缩放）。
    public func resettingRotation() -> MapCamera {
        var next = self
        next.rotation = 0
        return next
    }

    /// 重置视图：中心 (0, 0)、缩放 1、旋转 0（保留视口尺寸）。
    public func reset() -> MapCamera {
        MapCamera(viewportWidth: viewportWidth, viewportHeight: viewportHeight)
    }
}

/// 比例尺图形信息（状态栏）。
public struct MapScaleBar: Equatable, Sendable {
    /// 比例尺条在屏幕上的长度（点）。
    public let points: Double
    /// 可读距离文案（如 `2 km`、`500 m`）。
    public let label: String

    public init(points: Double, label: String) {
        self.points = points
        self.label = label
    }
}

/// 状态栏格式化纯逻辑：CRS、坐标、比例尺、旋转角。
public enum MapStatusModel {
    /// 常用地理坐标系 EPSG 代码（坐标单位为度）。
    public static let geographicEPSG: Set<Int> = [
        4326, 4490, 4214, 4610, 4269, 4258, 4267, 4322, 4283, 4612, 4258,
    ]

    /// 解析 CRS 字符串中的 EPSG 代码（支持 `EPSG:4326`、`urn:ogc:def:crs:EPSG::4326` 等）。
    public static func epsgCode(_ crs: String?) -> Int? {
        guard let crs else { return nil }
        let upper = crs.uppercased()
        if let range = upper.range(of: "EPSG") {
            let tail = upper[range.upperBound...]
            if let start = tail.firstIndex(where: { $0.isNumber }) {
                let digits = tail[start...].prefix { $0.isNumber }
                if let code = Int(digits) {
                    return code
                }
            }
        }
        let trimmed = upper.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty, trimmed.allSatisfy({ $0.isNumber }) {
            return Int(trimmed)
        }
        return nil
    }

    /// 状态栏 CRS 文案。
    public static func crsLabel(_ crs: String?) -> String {
        guard let raw = crs?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
            return "未设置"
        }
        if let code = epsgCode(raw) {
            return "EPSG:\(code)"
        }
        return raw
    }

    /// 是否为地理坐标系（经纬度）。
    public static func isGeographic(_ crs: String?) -> Bool {
        guard let raw = crs?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
            return false
        }
        if let code = epsgCode(raw), geographicEPSG.contains(code) {
            return true
        }
        let upper = raw.uppercased()
        return upper.contains("CRS84")
            || upper.contains("WGS 84")
            || upper.contains("GEOGCS")
            || upper.contains("GEODCRS")
            || upper.contains("GEOGRAPHIC")
    }

    private static func format(_ fmt: String, _ args: CVarArg...) -> String {
        String(format: fmt, locale: Locale(identifier: "en_US_POSIX"), arguments: args)
    }

    /// 千分位分组整数（避免依赖 Locale 的 NumberFormatter）。
    public static func groupedInteger(_ value: Double) -> String {
        guard value.isFinite else { return "0" }
        let clamped = min(max(value.rounded(), 0), 9_007_199_254_740_992)
        let digits = String(Int64(clamped))
        var result = ""
        for (index, character) in digits.enumerated() {
            if index > 0, (digits.count - index) % 3 == 0 {
                result.append(",")
            }
            result.append(character)
        }
        return result
    }

    /// 光标坐标文案：地理坐标系显示度（6 位小数），投影/未设置显示数值。
    public static func coordinateText(world: MapPoint, crs: String?) -> String {
        guard world.x.isFinite, world.y.isFinite else { return "—" }
        if crs == nil || crs?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == true {
            return format("X %.4f  Y %.4f", world.x, world.y)
        }
        if isGeographic(crs) {
            return format("X %.6f°  Y %.6f°", world.x, world.y)
        }
        return format("X %.2f  Y %.2f", world.x, world.y)
    }

    /// 每地图单位对应的米数：地理坐标系按纬度近似，投影坐标系按米，未设置返回 `nil`。
    public static func metersPerMapUnit(crs: String?, centerY: Double = 0) -> Double? {
        guard let crs, !crs.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return nil
        }
        guard isGeographic(crs) else { return 1.0 }
        let latitude = centerY.isFinite ? centerY * Double.pi / 180 : 0
        return 111_320 * max(cos(latitude), 0.01)
    }

    /// 比例尺分母（`1:N` 中的 N）：按 96 DPI（1 px = 0.0254/96 m）估算。
    public static func scaleDenominator(scale: Double, crs: String?, centerY: Double = 0) -> Double? {
        guard scale.isFinite, scale > 0,
              let metersPerUnit = metersPerMapUnit(crs: crs, centerY: centerY) else {
            return nil
        }
        let metersPerPixel = metersPerUnit / scale
        let denominator = metersPerPixel * 96 / 0.0254
        guard denominator.isFinite, denominator > 0 else { return nil }
        return denominator
    }

    /// 比例尺文案（如 `1:50,000`）；无 CRS 或无有效缩放返回 `nil`。
    public static func scaleRatioText(scale: Double, crs: String?, centerY: Double = 0) -> String? {
        guard let denominator = scaleDenominator(scale: scale, crs: crs, centerY: centerY) else {
            return nil
        }
        return "1:\(groupedInteger(max(1, denominator)))"
    }

    /// 选择与目标像素宽度匹配的“好看”距离（1/2/5 × 10^n）。
    public static func scaleBar(
        scale: Double,
        crs: String?,
        centerY: Double = 0,
        targetPoints: Double = 80
    ) -> MapScaleBar? {
        guard targetPoints.isFinite, targetPoints > 0,
              scale.isFinite, scale > 0,
              let metersPerUnit = metersPerMapUnit(crs: crs, centerY: centerY) else {
            return nil
        }
        let metersPerPoint = metersPerUnit / scale
        guard metersPerPoint.isFinite, metersPerPoint > 0 else { return nil }
        let targetMeters = metersPerPoint * targetPoints
        let exponent = floor(log10(targetMeters))
        let base = pow(10, exponent)
        let candidates = [1.0, 2.0, 5.0, 10.0].map { $0 * base }
        let chosen = candidates.last { $0 <= targetMeters } ?? base
        let points = chosen / metersPerPoint
        let label: String
        if chosen >= 1000 {
            label = "\(trimNumber(chosen / 1000)) km"
        } else {
            label = "\(trimNumber(chosen)) m"
        }
        return MapScaleBar(points: points, label: label)
    }

    private static func trimNumber(_ value: Double) -> String {
        if value >= 1, abs(value.rounded() - value) < 1e-9 {
            return String(Int64(value.rounded()))
        }
        var text = format("%.2f", value)
        while text.hasSuffix("0") { text.removeLast() }
        if text.hasSuffix(".") { text.removeLast() }
        return text
    }

    /// 旋转角文案（度，归一化到 (-180, 180]）。
    public static func rotationText(radians: Double) -> String {
        let normalized = MapCamera.normalizeAngle(radians)
        let degrees = normalized * 180 / Double.pi
        if abs(degrees) < 0.05 {
            return "0°"
        }
        return format("%.1f°", degrees)
    }
}

/// 地图交互控制器：手势/快捷键 → `view.set` 命令总线 → Store 投影；并维护光标地图坐标。
///
/// 所有相机与光标变更以视图点（左上原点、Y 向下）为输入，内部按 `scaleFactor` 转为物理像素；
/// 每次提交后立即刷新 Store 投影，保证状态栏与后续手势读取到最新视图。
@MainActor
@Observable
public final class MapInteractionController {
    /// 光标处的地图坐标（光标不在画布内为 `nil`）。
    public private(set) var cursorWorld: MapPoint?
    /// 最近一次画布缩放因子（物理像素/点）。
    public private(set) var scaleFactor: Double = 1
    /// 是否正在手势/拖拽中（供状态栏或调试显示）。
    public private(set) var isInteracting: Bool = false

    @ObservationIgnored public weak var store: EngineStore?
    @ObservationIgnored private var lastCursorViewPoint: MapPoint?
    @ObservationIgnored private var pendingViewportPoints: (width: Double, height: Double)?
    @ObservationIgnored private var lastAppliedViewport: (width: Double, height: Double)?

    public init(store: EngineStore? = nil) {
        self.store = store
    }

    /// 绑定/切换引擎 Store，并在已有视口信息时同步视口尺寸。
    public func attach(store: EngineStore?) {
        self.store = store
        applyViewportIfNeeded(force: true)
        refreshCursor()
    }

    /// 当前相机（来自 Store 投影；无 Store 时为默认相机）。
    public var camera: MapCamera {
        guard let store else { return MapCamera() }
        return MapCamera(store.view)
    }

    /// 同步画布视口（视图点尺寸 + 缩放因子）：物理视口变化时经 `view.set` 写入引擎。
    public func updateViewport(widthPoints: Double, heightPoints: Double, scaleFactor: Double) {
        guard widthPoints.isFinite, heightPoints.isFinite, widthPoints > 0, heightPoints > 0,
              scaleFactor.isFinite, scaleFactor > 0 else {
            return
        }
        if self.scaleFactor != scaleFactor {
            self.scaleFactor = scaleFactor
        }
        let physicalWidth = (widthPoints * scaleFactor).rounded()
        let physicalHeight = (heightPoints * scaleFactor).rounded()
        pendingViewportPoints = (physicalWidth, physicalHeight)
        applyViewportIfNeeded(force: false)
        refreshCursor()
    }

    private func applyViewportIfNeeded(force: Bool) {
        guard let store, let target = pendingViewportPoints else { return }
        let current = camera
        if !force,
           let last = lastAppliedViewport,
           abs(last.width - target.width) < 0.5,
           abs(last.height - target.height) < 0.5,
           abs(current.viewportWidth - target.width) < 0.5,
           abs(current.viewportHeight - target.height) < 0.5 {
            return
        }
        if abs(current.viewportWidth - target.width) < 0.5,
           abs(current.viewportHeight - target.height) < 0.5 {
            lastAppliedViewport = target
            return
        }
        let next = current.withViewport(width: target.width, height: target.height)
        lastAppliedViewport = target
        commit(next)
        _ = store
    }

    // MARK: - 相机操作（视图点输入）

    /// 平移：`dx/dy` 为内容在视图上的位移（点，X 右 Y 下）。
    public func pan(byViewDeltaX dx: Double, dy: Double) {
        guard dx.isFinite, dy.isFinite else { return }
        let current = camera
        let next = current.panning(
            byScreenDelta: MapScreenPoint(x: dx * scaleFactor, y: dy * scaleFactor)
        )
        commit(next)
        refreshCursor()
    }

    /// 以视图点为锚点缩放（缺省为视口中心）；`factor > 1` 放大。
    public func zoom(by factor: Double, anchorViewPoint: MapPoint? = nil) {
        guard factor.isFinite, factor > 0 else { return }
        let anchor = anchorViewPoint.map {
            MapScreenPoint(x: $0.x * scaleFactor, y: $0.y * scaleFactor)
        }
        commit(camera.zooming(by: factor, anchor: anchor))
        refreshCursor()
    }

    /// 以视图点为锚点顺时针旋转（弧度）。
    public func rotate(byClockwiseRadians delta: Double, anchorViewPoint: MapPoint? = nil) {
        guard delta.isFinite, delta != 0 else { return }
        let anchor = anchorViewPoint.map {
            MapScreenPoint(x: $0.x * scaleFactor, y: $0.y * scaleFactor)
        }
        commit(camera.rotating(byClockwise: delta, anchor: anchor))
        refreshCursor()
    }

    /// 重置旋转（保持中心地图点与缩放）。
    public func resetRotation() {
        commit(camera.resettingRotation())
        refreshCursor()
    }

    /// 重置视图中心/缩放/旋转（保留视口尺寸）。
    public func resetView() {
        commit(camera.reset())
        refreshCursor()
    }

    // MARK: - 光标

    /// 光标移动到视图点（左上原点、Y 向下、点单位）时更新坐标显示。
    public func cursorMoved(toViewPoint point: MapPoint) {
        lastCursorViewPoint = point
        let world = camera.screenToWorld(
            MapScreenPoint(x: point.x * scaleFactor, y: point.y * scaleFactor)
        )
        if world.x.isFinite, world.y.isFinite {
            cursorWorld = world
        } else {
            cursorWorld = nil
        }
    }

    /// 光标离开画布：清除坐标显示。
    public func cursorExited() {
        lastCursorViewPoint = nil
        cursorWorld = nil
    }

    private func refreshCursor() {
        guard let point = lastCursorViewPoint else { return }
        cursorMoved(toViewPoint: point)
    }

    public func setInteracting(_ active: Bool) {
        if isInteracting != active {
            isInteracting = active
        }
    }

    // MARK: - 命令提交

    /// 经命令总线写入引擎并立即投影事件（`view.set` 不进入撤销栈）。
    private func commit(_ next: MapCamera) {
        guard let store else { return }
        let params: [String: Any] = [
            "center_x": next.centerX,
            "center_y": next.centerY,
            "scale": next.scale,
            "rotation": next.rotation,
            "viewport_width": next.viewportWidth,
            "viewport_height": next.viewportHeight,
        ]
        _ = try? store.execute("view.set", params: params)
        store.flushPendingEvents()
    }
}

/// 菜单命令通过聚焦场景值访问当前窗口的地图交互控制器。
private struct MapInteractionFocusedKey: FocusedValueKey {
    typealias Value = MapInteractionController
}

extension FocusedValues {
    public var mapInteraction: MapInteractionController? {
        get { self[MapInteractionFocusedKey.self] }
        set { self[MapInteractionFocusedKey.self] = newValue }
    }
}