//! Compile the testrun device media bridge.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        canonic_driver_kit_build::objc("testrun_device_media", &["native/device_media.m"]);
        for framework in [
            "Foundation",
            "CoreImage",
            "ImageIO",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "AVFoundation",
            "VideoToolbox",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
