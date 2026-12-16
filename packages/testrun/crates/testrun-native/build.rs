//! Native compilation belongs to the FFI provider.
use canonic_testrun_build::{ArtifactCache, fingerprint, inputs};
use std::path::{Path, PathBuf};
fn main() {
    native_regexp();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rerun-if-changed=../../native/browser_media_linux.c");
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
        build.file("../../native/browser_media_linux.c").std("c11");
        for flag in String::from_utf8(flags.stdout)
            .expect("pkg-config flags")
            .split_whitespace()
        {
            build.flag(flag);
        }
        build.compile("testrun_browser_media");
        println!("cargo:rustc-link-lib=dl");
    }
    println!("cargo:rerun-if-changed=../../native/simulator.m");
    println!("cargo:rerun-if-changed=../../native/device_media.m");
    println!("cargo:rerun-if-changed=../../native/audio.m");
    println!("cargo:rerun-if-changed=../../native/browser_media.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        native_bridge();
        for framework in [
            "Foundation",
            "AppKit",
            "CoreImage",
            "ImageIO",
            "CoreGraphics",
            "IOSurface",
            "VideoToolbox",
            "CoreMedia",
            "CoreVideo",
            "AVFoundation",
            "AudioToolbox",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=../../native/browser_media_windows.cpp");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file("../../native/browser_media_windows.cpp")
            .compile("testrun_browser_media");
        println!("cargo:rustc-link-lib=mfuuid");
        println!("cargo:rustc-link-lib=ole32");
    }
}
fn native_bridge() {
    let mut build = cc::Build::new();
    build
        .file("../../native/simulator.m")
        .file("../../native/device_media.m")
        .file("../../native/audio.m")
        .file("../../native/browser_media.m")
        .flag("-fobjc-arc")
        .flag("-fblocks");
    // Resolve the tools on every run so cc's environment watches remain active.
    let compiler = build.get_compiler().to_command();
    let archiver = build.get_archiver();
    let mut configuration = vec![format!("{compiler:?}"), format!("{archiver:?}")];
    configuration.push(tool_version(compiler.get_program(), "--version"));
    let mut files = inputs(Path::new("../../native"), &["m", "h"]);
    files.extend([
        "build.rs".into(),
        "../testrun-build/src/lib.rs".into(),
        "../testrun-foundation/src/hex.rs".into(),
    ]);
    let key = fingerprint(&files, &configuration);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let cache = ArtifactCache::new(&out, "libtestrun_simulator.a");
    if cache.current(&key) {
        println!("cargo:rustc-link-lib=static=testrun_simulator");
        println!("cargo:rustc-link-search=native={}", out.display());
    } else {
        cache.invalidate();
        build.compile("testrun_simulator");
        cache.commit(&key);
    }
}
fn native_regexp() {
    let mut build = cc::Build::new();
    build
        .file("../../native/browser-regexp/bridge.c")
        .file("../../native/browser-regexp/vendor/libregexp.c")
        .file("../../native/browser-regexp/vendor/libunicode.c")
        .include("../../native/browser-regexp/vendor")
        .define("CONFIG_ALL_UNICODE", None)
        .std("c11");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        // Strict C11 hides the POSIX clock, pthread and readlink declarations.
        build.define("_POSIX_C_SOURCE", "200809L");
    }
    let tool = build.get_compiler();
    // MSVC's help banner identifies the compiler and exits successfully
    // without a source file. Its --version and /Bv probes exit with errors.
    let version_argument = if tool.is_like_msvc() {
        "/?"
    } else {
        "--version"
    };
    let compiler = tool.to_command();
    let archiver = build.get_archiver();
    let configuration = vec![
        format!("{compiler:?}"),
        format!("{archiver:?}"),
        tool_version(compiler.get_program(), version_argument),
    ];
    let mut files = inputs(Path::new("../../native/browser-regexp"), &["c", "h"]);
    files.extend([
        "build.rs".into(),
        "../testrun-build/src/lib.rs".into(),
        "../testrun-foundation/src/hex.rs".into(),
    ]);
    let key = fingerprint(&files, &configuration);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let cache = ArtifactCache::new(&out, "libtestrun_browser_regexp.a");
    if cache.current(&key) {
        println!("cargo:rustc-link-lib=static=testrun_browser_regexp");
        println!("cargo:rustc-link-search=native={}", out.display());
    } else {
        cache.invalidate();
        build.compile("testrun_browser_regexp");
        cache.commit(&key);
    }
}
fn tool_version(program: &std::ffi::OsStr, argument: &str) -> String {
    let output = std::process::Command::new(program)
        .arg(argument)
        .output()
        .expect("Read build tool version");
    assert!(output.status.success(), "Read build tool version");
    format!("{:?}{:?}", output.stdout, output.stderr)
}
