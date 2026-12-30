// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "Afterimage",
    platforms: [.macOS(.v15)],
    targets: [
        .executableTarget(
            name: "Afterimage",
            path: "Sources/Afterimage",
            swiftSettings: [.swiftLanguageMode(.v5)]
        )
    ]
)
