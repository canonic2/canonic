//! Compile the testrun browser media bridge.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rerun-if-changed=native/browser_media_linux.c");
        println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
        println!("cargo:rerun-if-env-changed=PKG_CONFIG_SYSROOT_DIR");
        println!("cargo:rerun-if-env-changed=PKG_CONFIG_LIBDIR");
        let flags = std::process::Command::new("pkg-config")
            .args(["--cflags", "gstreamer-app-1.0"])
            .output()
            .expect("Linux builds require pkg-config and libgstreamer-plugins-base1.0-dev");
        assert!(
            flags.status.success(),
            "Linux builds require libgstreamer1.0-dev and libgstreamer-plugins-base1.0-dev"
        );
        let mut build = cc::Build::new();
        build.file("native/browser_media_linux.c").std("c11");
        for flag in String::from_utf8(flags.stdout)
            .expect("pkg-config flags")
            .split_whitespace()
        {
            build.flag(flag);
        }
        build.compile("testrun_browser_media");
        println!("cargo:rustc-link-lib=dl");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        canonic_driver_kit_build::objc("testrun_browser_media", &["native/browser_media.m"]);
        for framework in [
            "Foundation",
            "CoreImage",
            "ImageIO",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "AVFoundation",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=native/browser_media_windows.cpp");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file("native/browser_media_windows.cpp")
            .compile("testrun_browser_media");
        println!("cargo:rustc-link-lib=mfuuid");
        println!("cargo:rustc-link-lib=ole32");
    }
}
