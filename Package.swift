// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Mousetrap",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "Mousetrap", targets: ["Mousetrap"])
    ],
    dependencies: [
        .package(url: "https://github.com/sindresorhus/KeyboardShortcuts", from: "2.0.0"),
        .package(url: "https://github.com/sparkle-project/Sparkle", from: "2.10.1")
    ],
    targets: [
        .executableTarget(
            name: "Mousetrap",
            dependencies: [
                .product(name: "KeyboardShortcuts", package: "KeyboardShortcuts"),
                .product(name: "Sparkle", package: "Sparkle")
            ],
            path: "Sources"
        )
    ]
)
