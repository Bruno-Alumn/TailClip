// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "TailClip",
    platforms: [.macOS("14.0")],
    targets: [
        .executableTarget(
            name: "TailClip",
            path: "Sources/TailClip"
        ),
        .testTarget(
            name: "TailClipTests",
            dependencies: ["TailClip"],
            path: "Tests/TailClipTests"
        ),
    ]
)
