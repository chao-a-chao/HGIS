// swift-tools-version: 6.0
import Foundation
import PackageDescription

// 由 `cargo xtask gen-bindings [--release]` 生成的 UniFFI 绑定位于：
//   Sources/HGISFFI/hgis_ffi.swift
//   Sources/hgis_ffiFFI/include/hgis_ffiFFI.h
// 链接用的静态库位于 target/ffi-link/<profile>/libhgis_ffi.a。
// 通过环境变量 HGIS_FFI_PROFILE 选择 debug / release（默认 debug）。
let repoRoot = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent() // apps/HGIS
    .deletingLastPathComponent() // apps
    .deletingLastPathComponent() // 仓库根
let ffiProfile = ProcessInfo.processInfo.environment["HGIS_FFI_PROFILE"] ?? "debug"
let ffiLibDir = repoRoot.appendingPathComponent("target/ffi-link/\(ffiProfile)").path

let package = Package(
    name: "HGIS",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "HGIS", targets: ["HGIS"]),
        .library(name: "HGISKit", targets: ["HGISKit"]),
        .library(name: "HGISFFI", targets: ["HGISFFI"]),
    ],
    targets: [
        .target(
            name: "hgis_ffiFFI",
            path: "Sources/hgis_ffiFFI",
            publicHeadersPath: "include"
        ),
        .target(
            name: "HGISFFI",
            dependencies: ["hgis_ffiFFI"],
            path: "Sources/HGISFFI",
            linkerSettings: [
                .unsafeFlags(["-L", ffiLibDir, "-lhgis_ffi"]),
                // libhgis_ffi.a 内含内置 PROJ 的 C++ 目标文件，需要显式链接 libc++。
                .linkedLibrary("c++"),
                .linkedFramework("Metal"),
                .linkedFramework("QuartzCore"),
                .linkedFramework("CoreGraphics"),
                .linkedFramework("Foundation"),
            ]
        ),
        .target(
            name: "HGISKit",
            dependencies: ["HGISFFI"],
            path: "Sources/HGISKit"
        ),
        .executableTarget(
            name: "HGIS",
            dependencies: ["HGISKit"],
            path: "Sources/HGIS"
        ),
        .testTarget(
            name: "HGISTests",
            dependencies: ["HGISKit", "HGISFFI"],
            path: "Tests/HGISTests"
        ),
    ]
)
