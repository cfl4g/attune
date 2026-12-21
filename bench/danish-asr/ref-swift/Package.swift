// swift-tools-version: 6.0
// Reference runner: today's Swift Attune Danish path, same packages and settings.
import PackageDescription

let package = Package(
    name: "attune-ref",
    platforms: [.macOS(.v15)],
    dependencies: [
        .package(url: "https://github.com/FluidInference/FluidAudio.git", exact: "0.15.7"),
        .package(url: "https://github.com/argmaxinc/WhisperKit.git", exact: "1.1.0"),
    ],
    targets: [
        .executableTarget(
            name: "attune-ref",
            dependencies: [
                .product(name: "FluidAudio", package: "FluidAudio"),
                .product(name: "WhisperKit", package: "WhisperKit"),
            ]
        )
    ]
)
