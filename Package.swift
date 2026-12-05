// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "MacConky",
    platforms: [.macOS(.v12)],
    products: [
        .executable(name: "macconky", targets: ["MacConky"])
    ],
    targets: [
        .target(
            name: "CSensors",
            path: "Sources/CSensors",
            linkerSettings: [
                .linkedFramework("IOKit"),
                .linkedFramework("CoreFoundation"),
            ]
        ),
        .executableTarget(
            name: "MacConky",
            dependencies: ["CSensors"],
            path: "Sources/MacConky",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("IOKit"),
                .linkedFramework("CoreWLAN"),
            ]
        ),
    ]
)
