import Foundation
import Testing

import HGISFFI
import HGISKit

@Suite("UniFFI 桥接")
struct BridgeTests {
    @Test("同步 hello 调用返回名称与版本")
    func helloIsSynchronous() {
        let text = RustBridge.hello(name: "Swift")
        #expect(text.contains("Swift"))
        #expect(text.contains("HGIS"))
        #expect(text.contains("0.1.0"))
    }

    @Test("异步 ping 调用成功并保留延迟与引擎层级")
    func pingIsAsync() async throws {
        let clock = ContinuousClock()
        let start = clock.now
        let info = try await RustBridge.ping(delayMs: 60)
        let elapsed = clock.now - start

        #expect(info.name == "HGIS")
        #expect(info.version == "0.1.0")
        #expect(info.layer == 5)
        #expect(info.delayedMs == 60)
        // 验证确实在 Rust tokio 运行时中等待了指定时间。
        #expect(elapsed >= .milliseconds(50))
    }

    @Test("Rust 错误映射为 Swift Error")
    func errorsMapToSwiftError() async {
        await #expect(throws: FfiError.InvalidInput("示例：参数不合法")) {
            try await RustBridge.fail(kind: "input")
        }
        await #expect(throws: FfiError.Unsupported("示例：暂不支持该格式")) {
            try await RustBridge.fail(kind: "unsupported")
        }
        await #expect(throws: FfiError.Cancelled) {
            try await RustBridge.fail(kind: "cancelled")
        }

        do {
            try await RustBridge.fail(kind: "boom")
            Issue.record("fail(kind: \"boom\") 应当抛出错误")
        } catch let error as FfiError {
            guard case .Internal(let message) = error else {
                Issue.record("期望 Internal，实际为 \(error)")
                return
            }
            #expect(message.contains("boom"))
        } catch {
            Issue.record("错误未映射为 FfiError: \(error)")
        }
    }

    @Test("抛出的错误可被当作标准 Swift Error 捕获")
    func errorIsSwiftError() async {
        var caught: (any Error)?
        do {
            try await RustBridge.fail(kind: "input")
        } catch {
            caught = error
        }
        #expect(caught is FfiError)
        let localized = (caught as? FfiError)?.errorDescription ?? ""
        #expect(localized.contains("InvalidInput"))
    }

    @Test("Bridge 对象跨语言持有状态并支持异步调用")
    func bridgeObjectWorks() async throws {
        let client = RustBridgeClient()
        #expect(client.hello(name: "Object").contains("Object"))

        let info = try await client.ping(delayMs: 10)
        #expect(info.name == "HGIS")
        #expect(info.layer == 5)

        await #expect(throws: FfiError.Cancelled) {
            try await client.fail(kind: "cancelled")
        }
    }
}
