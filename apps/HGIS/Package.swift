// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "HGIS",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "HGIS", targets: ["HGIS"]),
        .library(name: "HGISKit", targets: ["HGISKit"]),
    ],
    targets: [
        .target(name: "HGISKit", path: "Sources/HGISKit"),
        .executableTarget(
            name: "HGIS",
            dependencies: ["HGISKit"],
            path: "Sources/HGIS"
        ),
        .testTarget(
            name: "HGISTests",
            dependencies: ["HGISKit"],
            path: "Tests/HGISTests"
        ),
    ]
)
