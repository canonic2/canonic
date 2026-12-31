//! Cache an Objective-C bridge by source files and compiler.
use crate::{ArtifactCache, fingerprint};
use std::path::PathBuf;

pub fn compile(name: &str, sources: &[&str]) {
    let mut build = cc::Build::new();
    for file in sources {
        println!("cargo:rerun-if-changed={file}");
        build.file(file);
    }
    build.flag("-fobjc-arc").flag("-fblocks");
    // Resolve the tools on every run so cc's environment watches remain active.
    let compiler = build.get_compiler().to_command();
    let archiver = build.get_archiver();
    let mut configuration = vec![format!("{compiler:?}"), format!("{archiver:?}")];
    configuration.push(tool_version(compiler.get_program(), "--version"));
    let mut files = sources.iter().map(PathBuf::from).collect::<Vec<_>>();
    files.push("build.rs".into());
    let key = fingerprint(&files, &configuration);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let cache = ArtifactCache::new(&out, &format!("lib{name}.a"));
    if cache.current(&key) {
        println!("cargo:rustc-link-lib=static={name}");
        println!("cargo:rustc-link-search=native={}", out.display());
    } else {
        cache.invalidate();
        build.compile(name);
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
