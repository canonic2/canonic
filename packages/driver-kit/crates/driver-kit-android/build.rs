//! Compile Android helpers with the existing selected toolchain contract.
use canonic_driver_kit_build::{ArtifactCache, fingerprint, inputs};
use std::path::{Path, PathBuf};
fn main() {
    android_helper();
}
fn tool_version(program: &std::ffi::OsStr, argument: &str) -> String {
    let output = std::process::Command::new(program)
        .arg(argument)
        .output()
        .expect("Read build tool version");
    assert!(output.status.success(), "Read build tool version");
    format!("{:?}{:?}", output.stdout, output.stderr)
}
fn android_sdk() -> PathBuf {
    std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                return PathBuf::from(
                    std::env::var_os("LOCALAPPDATA")
                        .expect("LOCALAPPDATA or ANDROID_HOME required"),
                )
                .join("Android/Sdk");
            }
            let home =
                PathBuf::from(std::env::var_os("HOME").expect("HOME or ANDROID_HOME required"));
            if cfg!(target_os = "macos") {
                home.join("Library/Android/sdk")
            } else {
                home.join("Android/Sdk")
            }
        })
}

fn java_tool(name: &str) -> PathBuf {
    std::env::var_os("JAVA_HOME").map_or_else(
        || name.into(),
        |home| {
            let executable = PathBuf::from(home).join("bin").join(name);
            if cfg!(windows) {
                executable.with_extension("exe")
            } else {
                executable
            }
        },
    )
}

fn d8_command(tool: &Path) -> std::process::Command {
    use std::process::Command;
    if cfg!(windows) {
        // The Windows build tools ship a batch launcher. Invoke the same
        // pinned D8 jar directly so local and generated paths stay literal.
        let mut command = Command::new(java_tool("java"));
        command.arg("-cp").arg(tool).arg("com.android.tools.r8.D8");
        command
    } else {
        Command::new(tool)
    }
}

fn android_configuration(javac: &Path, sdk_inputs: &[&Path]) -> Vec<String> {
    let mut configuration = vec![
        format!("{javac:?}"),
        tool_version(javac.as_os_str(), "-version"),
        format!("JAVA_HOME={:?}", std::env::var_os("JAVA_HOME")),
    ];
    if cfg!(windows) {
        let java = java_tool("java");
        configuration.push(format!("{java:?}"));
        configuration.push(tool_version(java.as_os_str(), "-version"));
    }
    for path in sdk_inputs {
        println!("cargo:rerun-if-changed={}", path.display());
        // SDK artifacts use Cargo's path/mtime change model; avoid hashing
        // tens of megabytes of SDK binaries on every Rust edit.
        let metadata = std::fs::metadata(path).expect("Inspect Android build tool");
        configuration.push(format!(
            "{path:?}:{}:{:?}",
            metadata.len(),
            metadata.modified().expect("Android build tool timestamp")
        ));
    }
    configuration
}

/// Each helper package, the DEX it becomes and the oldest Android it runs on.
const HELPERS: [(&str, &str, &str); 4] = [
    ("media", "classes.dex", "31"),
    ("focus", "focus.dex", "24"),
    ("capture", "capture.dex", "31"),
    ("pointer", "pointer.dex", "24"),
];

fn android_helper() {
    use std::process::Command;
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT", "JAVA_HOME"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    println!("cargo:rerun-if-changed=helper/android");
    let sdk = android_sdk();
    let jar = sdk.join("platforms/android-36/android.jar");
    let d8_jar = sdk.join("build-tools/36.0.0/lib/d8.jar");
    let d8 = if cfg!(windows) {
        d8_jar.clone()
    } else {
        sdk.join("build-tools/36.0.0/d8")
    };
    assert!(
        jar.is_file() && d8.is_file(),
        "Building Testrun requires Android SDK platform 36 and Build Tools 36.0.0; set ANDROID_HOME"
    );
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let javac = java_tool("javac");
    let sources = inputs(Path::new("helper/android"), &["java"]);
    let mut sdk_inputs: Vec<&Path> = vec![&jar, &d8_jar];
    if d8 != d8_jar {
        sdk_inputs.push(&d8);
    }
    let configuration = android_configuration(&javac, &sdk_inputs);
    let mut files = sources.clone();
    files.push("build.rs".into());
    let key = fingerprint(&files, &configuration);
    let caches = HELPERS.map(|(_, dex, _)| ArtifactCache::new(&out, dex));
    if caches.iter().all(|cache| cache.current(&key)) {
        return;
    }
    for cache in &caches {
        cache.invalidate();
    }
    let classes = out.join("helper-classes");
    if classes.exists() {
        std::fs::remove_dir_all(&classes).expect("Clean helper classes");
    }
    std::fs::create_dir_all(&classes).expect("Create helper classes");
    assert!(
        Command::new(javac)
            .args([
                "-source",
                "8",
                "-target",
                "8",
                "-Xlint:-options",
                "-bootclasspath"
            ])
            .arg(&jar)
            .arg("-d")
            .arg(&classes)
            .args(&sources)
            .status()
            .expect("Run javac (JDK 17+ required)")
            .success(),
        "Android helper compilation failed"
    );
    for ((package, dex, min_api), cache) in HELPERS.into_iter().zip(&caches) {
        let compiled = compile_dex(
            &classes.join("io/canonic/testrun").join(package),
            min_api,
            &jar,
            &d8,
        );
        std::fs::rename(compiled, out.join(dex)).expect("Publish helper DEX");
        cache.commit(&key);
    }
}

/// Compile one package's classes, and return the DEX beside them.
fn compile_dex(package: &Path, min_api: &str, jar: &Path, d8: &Path) -> PathBuf {
    let mut classes: Vec<_> = std::fs::read_dir(package)
        .expect("Read helper classes")
        .map(|entry| entry.expect("Helper class entry").path())
        .collect();
    classes.sort();
    assert!(
        d8_command(d8)
            .args(["--min-api", min_api, "--lib"])
            .arg(jar)
            .arg("--output")
            .arg(package)
            .args(classes)
            .status()
            .expect("Run Android D8")
            .success(),
        "Android DEX compilation failed for {}",
        package.display()
    );
    package.join("classes.dex")
}
