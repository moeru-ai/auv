// swift-tools-version: 5.5
// The swift-tools-version declares the minimum version of Swift required to build this package.

import Foundation
import PackageDescription

let package = Package(
    name: "AuvMacosNative",
    platforms: [
        .macOS(.v10_15)
    ],
    products: [
        .library(
            name: "AuvMacosNative",
            type: .static,
            targets: ["AuvMacosNative"]
        ),
    ],
    targets: [
        .target(
            name: "AuvMacosNative",
            dependencies: ["ApplicationActivation", "DisplayGeometry"],
            swiftSettings: [
                .unsafeFlags([
                    "-import-objc-header",
                    // NOTICE: The generated bridge is ignored by git and must be created with
                    // `scripts/generate-swift-bridge` before SwiftPM or SourceKit validation.
                    // Swift Build may run from the parent of the package directory.
                    URL(fileURLWithPath: #filePath).deletingLastPathComponent()
                        .appendingPathComponent("Sources/AuvMacosNative/Generated/native-bridging-header.h").path
                ])
            ]
        ),
        // Pure decision tests must link without the Rust symbols supplied by Cargo.
        .target(name: "ApplicationActivation"),
        .testTarget(name: "ApplicationActivationTests", dependencies: ["ApplicationActivation"]),
        .target(name: "DisplayGeometry"),
        .testTarget(name: "DisplayGeometryTests", dependencies: ["DisplayGeometry"]),
    ]
)
