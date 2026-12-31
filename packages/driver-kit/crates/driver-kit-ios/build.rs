//! Compile the testrun simulator bridge.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        canonic_driver_kit_build::objc(
            "testrun_simulator",
            &["native/simulator.m", "native/audio.m"],
        );
        for framework in [
            "Foundation",
            "CoreImage",
            "ImageIO",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "AVFoundation",
            "VideoToolbox",
            "AudioToolbox",
            "AppKit",
            "IOSurface",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
