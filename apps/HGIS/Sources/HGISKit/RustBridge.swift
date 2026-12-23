import Foundation
import HGISFFI

/// Rust 引擎桥接门面（T0004）。
///
/// HGISKit 内只通过这里访问 UniFFI 生成的绑定；后续 T0041/T0043 会把
/// 命令总线与事件流封装到同一层，UI 不需要直接接触生成的符号。
public enum RustBridge {
    /// 同步调用示例。
    public static func hello(name: String) -> String {
        HGISFFI.hello(name: name)
    }

    /// 异步调用示例（Rust tokio 运行时 + Swift async/await）。
    public static func ping(delayMs: UInt64 = 0) async throws -> PingInfo {
        try await HGISFFI.ping(delayMs: delayMs)
    }

    /// 错误映射示例：失败时抛出 `FfiError`（遵循 Swift `Error`）。
    public static func fail(kind: String) async throws {
        try await HGISFFI.fail(kind: kind)
    }
}

/// 持有 Rust 侧 `Bridge` 对象的客户端，验证 `#[uniffi::Object]` 跨语言调用。
public final class RustBridgeClient: Sendable {
    private let bridge: Bridge

    public init() {
        self.bridge = Bridge()
    }

    public func hello(name: String) -> String {
        bridge.hello(name: name)
    }

    public func ping(delayMs: UInt64 = 0) async throws -> PingInfo {
        try await bridge.ping(delayMs: delayMs)
    }

    public func fail(kind: String) async throws {
        try await bridge.fail(kind: kind)
    }
}
