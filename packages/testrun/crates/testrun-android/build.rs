//! Compile Android helpers with the existing selected toolchain contract.
use canonic_testrun_build::{ArtifactCache, fingerprint, inputs};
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

fn android_helper() {
    use std::process::Command;
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT", "JAVA_HOME"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    println!("cargo:rerun-if-changed=../../helper/android");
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
    let mut files = inputs(Path::new("../../helper/android"), &["java"]);
    let mut sdk_inputs: Vec<&Path> = vec![&jar, &d8_jar];
    if d8 != d8_jar {
        sdk_inputs.push(&d8);
    }
    let configuration = android_configuration(&javac, &sdk_inputs);
    files.extend([
        "build.rs".into(),
        "../testrun-build/src/lib.rs".into(),
        "../testrun-foundation/src/hex.rs".into(),
    ]);
    let key = fingerprint(&files, &configuration);
    let cache = ArtifactCache::new(&out, "classes.dex");
    let focus_cache = ArtifactCache::new(&out, "focus.dex");
    let capture_cache = ArtifactCache::new(&out, "capture.dex");
    if cache.current(&key) && focus_cache.current(&key) && capture_cache.current(&key) {
        return;
    }
    cache.invalidate();
    focus_cache.invalidate();
    capture_cache.invalidate();
    let classes = out.join("media-classes");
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
            .args([
                "../../helper/android/io/canonic/testrun/media/Shell.java",
                "../../helper/android/io/canonic/testrun/media/Probe.java",
                "../../helper/android/io/canonic/testrun/media/Main.java",
                "../../helper/android/io/canonic/testrun/media/Apps.java",
                "../../helper/android/io/canonic/testrun/focus/Main.java",
                "../../helper/android/io/canonic/testrun/focus/Tree.java",
                "../../helper/android/io/canonic/testrun/capture/Main.java",
                "../../helper/android/io/canonic/testrun/capture/Renderer.java"
            ])
            .status()
            .expect("Run javac (JDK 17+ required)")
            .success(),
        "Android helper compilation failed"
    );
    let directory = classes.join("io/canonic/testrun/media");
    let mut inputs: Vec<_> = std::fs::read_dir(directory)
        .expect("Read helper classes")
        .map(|e| e.expect("Class entry").path())
        .collect();
    inputs.sort();
    assert!(
        d8_command(&d8)
            .args(["--min-api", "31", "--lib"])
            .arg(&jar)
            .arg("--output")
            .arg(&out)
            .args(inputs)
            .status()
            .expect("Run Android D8")
            .success(),
        "Android DEX compilation failed"
    );
    cache.commit(&key);
    compile_focus_helper(&out, &classes, &jar, &d8);
    focus_cache.commit(&key);
    compile_capture_helper(&out, &classes, &jar, &d8);
    capture_cache.commit(&key);
}

fn compile_capture_helper(out: &Path, classes: &Path, jar: &Path, d8: &Path) {
    let output = out.join("capture-dex");
    std::fs::create_dir_all(&output).expect("Create capture DEX output");
    let mut files: Vec<_> = std::fs::read_dir(classes.join("io/canonic/testrun/capture"))
        .expect("Read capture helper classes")
        .map(|entry| entry.expect("Capture class entry").path())
        .collect();
    files.sort();
    assert!(
        d8_command(d8)
            .args(["--min-api", "31", "--lib"])
            .arg(jar)
            .arg("--output")
            .arg(&output)
            .args(files)
            .status()
            .expect("Run capture D8")
            .success(),
        "Capture DEX compilation failed"
    );
    std::fs::rename(output.join("classes.dex"), out.join("capture.dex"))
        .expect("Publish capture DEX");
}

fn compile_focus_helper(out: &Path, classes: &Path, jar: &Path, d8: &Path) {
    let focus_out = out.join("focus-dex");
    std::fs::create_dir_all(&focus_out).expect("Create focus DEX output");
    let mut focus_inputs: Vec<_> = std::fs::read_dir(classes.join("io/canonic/testrun/focus"))
        .expect("Read focus helper classes")
        .map(|entry| entry.expect("Focus class entry").path())
        .collect();
    focus_inputs.sort();
    assert!(
        d8_command(d8)
            .args(["--min-api", "24", "--lib"])
            .arg(jar)
            .arg("--output")
            .arg(&focus_out)
            .args(focus_inputs)
            .status()
            .expect("Run focus D8")
            .success(),
        "Focus DEX compilation failed"
    );
    std::fs::rename(focus_out.join("classes.dex"), out.join("focus.dex"))
        .expect("Publish focus DEX");
}
