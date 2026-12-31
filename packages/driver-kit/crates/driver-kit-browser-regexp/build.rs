//! Native compilation belongs to the FFI provider.
use canonic_driver_kit_build::{ArtifactCache, fingerprint, inputs};
use std::path::{Path, PathBuf};
fn main() {
    let mut build = cc::Build::new();
    build
        .file("native/browser-regexp/bridge.c")
        .file("native/browser-regexp/vendor/libregexp.c")
        .file("native/browser-regexp/vendor/libunicode.c")
        .include("native/browser-regexp/vendor")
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
    let mut files = inputs(Path::new("native/browser-regexp"), &["c", "h"]);
    files.push("build.rs".into());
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
