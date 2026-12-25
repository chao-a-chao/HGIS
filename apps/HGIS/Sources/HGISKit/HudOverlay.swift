import SwiftUI

/// 性能 HUD 叠加层：显示来自 Rust 调度器的帧率、帧时间、批次、显存、预取与降级状态。
///
/// 文本由 `renderer.hud().text` 格式化生成（与状态栏帧率同源、与 Instruments 对照的帧耗时口径一致）；
/// 叠加层不拦截鼠标事件，可随工具栏「HUD」按钮显示/隐藏。
public struct HudOverlay: View {
    @ObservedObject var telemetry: CanvasTelemetry

    public init(telemetry: CanvasTelemetry) {
        self.telemetry = telemetry
    }

    public var body: some View {
        if telemetry.showHUD {
            VStack(alignment: .leading, spacing: 0) {
                Text(telemetry.hudText.isEmpty ? "HUD: 等待首帧…" : telemetry.hudText)
                    .font(.system(size: 10, weight: .regular, design: .monospaced))
                    .foregroundStyle(.white)
                    .multilineTextAlignment(.leading)
                    .fixedSize(horizontal: true, vertical: true)
            }
            .padding(8)
            .background(Color.black.opacity(0.62), in: RoundedRectangle(cornerRadius: 6))
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .stroke(Color.white.opacity(0.15), lineWidth: 1)
            )
            .padding(10)
            .allowsHitTesting(false)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("性能 HUD")
            .accessibilityValue(telemetry.hudText)
        }
    }
}
