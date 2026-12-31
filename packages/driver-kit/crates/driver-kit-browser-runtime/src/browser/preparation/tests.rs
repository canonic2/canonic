//! Real archive fixtures verify extraction containment and cache corruption.
use super::*;
use manifest::Linux;
use std::fs;

#[test]
fn macos_browser_availability_uses_the_pinned_host() {
    for (arch, label) in [
        ("aarch64", "darwin-arm64-macos15"),
        ("x86_64", "darwin-x64-macos15"),
    ] {
        for kernel_major in [24, 25, 26, 27] {
            let host = Host::macos(arch, kernel_major).unwrap();
            for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
                let capabilities = capabilities_for_host(Some(host), engine);
                assert_eq!(capabilities["host"], label);
                assert_eq!(capabilities["lifecycle"]["available"], true);
                if arch == "aarch64" {
                    assert_eq!(
                        capabilities["lifecycle"]["acceptance"],
                        "pending-native-arm64"
                    );
                }
            }
        }
    }
    for host in [
        Host::macos("aarch64", 23),
        Host::macos("x86_64", 23),
        Host::macos("powerpc", 24),
        Host::macos("powerpc", 27),
    ] {
        assert!(host.is_none());
        let capabilities = capabilities_for_host(host, Engine::Webkit);
        assert!(capabilities["host"].is_null());
        assert_eq!(capabilities["lifecycle"]["available"], false);
    }
}

#[test]
fn newer_macos_doctor_reports_missing_native_bundles_without_preparing() {
    let temporary = tempfile::tempdir().unwrap();
    for arch in ["aarch64", "x86_64"] {
        let baseline = Host::macos(arch, 24).unwrap();
        for kernel_major in [25, 26, 27] {
            let host = Host::macos(arch, kernel_major).unwrap();
            for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
                let pinned = manifest::selected(baseline, engine).unwrap();
                let report = doctor_at(Some(host), temporary.path(), engine, true).unwrap();
                assert_eq!(report["hostSupported"], true);
                assert_eq!(report["state"], "not_prepared");
                assert_eq!(report["capabilities"]["host"], baseline.label());
                assert_eq!(report["missing"].as_array().unwrap().len(), pinned.len());
                assert_eq!(
                    report["downloadBytes"],
                    pinned.iter().map(|artifact| artifact.bytes).sum::<u64>()
                );
            }
        }
    }
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
}

#[test]
fn doctor_reports_an_intel_receipt_in_the_arm_cache() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let arm = Host::Macos15Arm64;
    let intel_artifact = Host::Macos15X64.chrome();
    let directory = root.join(intel_artifact.directory);
    assert_eq!(directory, root.join(arm.chrome().directory));
    private_tree(&directory).unwrap();
    let path = directory.join("verified.json");
    let mut receipt = json!({
        "id": intel_artifact.id,
        "archiveSha256": intel_artifact.sha256,
        "archiveBytes": intel_artifact.bytes,
        "treeSha256": "0".repeat(64),
    });
    crate::artifacts::write(&path, &serde_json::to_vec(&receipt).unwrap()).unwrap();
    let report = doctor_at(Some(arm), root, Engine::Chrome, false).unwrap();
    assert_eq!(report["state"], "cache_mismatch");
    assert_eq!(report["cacheMismatches"], json!([arm.chrome().id]));
    assert_eq!(report["downloadBytes"], 0);
    let report = doctor_at(Some(Host::Macos15X64), root, Engine::Chrome, false).unwrap();
    assert_eq!(report["state"], "prepared_unchecked");
    receipt.as_object_mut().unwrap().remove("treeSha256");
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let report = doctor_at(Some(Host::Macos15X64), root, Engine::Chrome, false).unwrap();
    assert_eq!(report["state"], "cache_mismatch");
}

#[test]
fn windows_arm64_selects_the_verified_x64_bundle_and_reports_emulation() {
    let root = tempfile::tempdir().unwrap();
    let x64 = Host::WindowsX64;
    let arm64 = Host::WindowsArm64 {
        x64_emulation: true,
    };
    assert_eq!(arm64.label(), "win32-arm64");
    assert_eq!(arm64.bundle_label(), x64.bundle_label());
    assert_eq!(arm64.node_executable_sha256(), x64.node_executable_sha256());

    for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
        let artifacts = manifest::selected(bundle_host_for(Some(arm64)).unwrap(), engine).unwrap();
        let native = manifest::selected(x64, engine).unwrap();
        assert_eq!(artifacts.len(), native.len());
        for (&artifact, native) in artifacts.iter().zip(native) {
            assert!(std::ptr::eq(artifact, native));
        }
        let report = doctor_at(Some(arm64), root.path(), engine, true).unwrap();
        assert_eq!(report["state"], "not_prepared");
        assert_eq!(report["hostSupported"], true);
        assert_eq!(report["capabilities"]["host"], "win32-arm64");
        assert_eq!(
            report["capabilities"]["bundle"],
            json!({"architecture":"x64","execution":"emulated","available":true})
        );
        assert_eq!(
            report["capabilities"]["lifecycle"]["acceptance"],
            "pending-native-arm64"
        );
        assert_eq!(report["missing"].as_array().unwrap().len(), artifacts.len());
        assert_eq!(
            report["downloadBytes"],
            artifacts.iter().map(|artifact| artifact.bytes).sum::<u64>()
        );

        for host in [x64, arm64] {
            for (console, modes) in [
                (false, json!(["headless"])),
                (true, json!(["headless", "headed"])),
            ] {
                let capabilities = capabilities_for_session(Some(host), engine, || console);
                let lifecycle = &capabilities["lifecycle"];
                assert_eq!(lifecycle["modes"], modes);
                assert_eq!(lifecycle["modesScope"], "inspecting-process");
                assert_eq!(
                    lifecycle["headedPrerequisite"],
                    "manager-active-windows-console-session"
                );
            }
        }
    }
}

#[test]
fn windows_arm64_without_x64_emulation_refuses_preparation_and_reports_no_downloads() {
    let root = tempfile::tempdir().unwrap();
    let host = Some(Host::WindowsArm64 {
        x64_emulation: false,
    });
    let error = bundle_host_for(host).err().unwrap();
    assert_eq!(error.code, "HOST_UNAVAILABLE");
    for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
        let report = doctor_at(host, root.path(), engine, true).unwrap();
        assert_eq!(report["state"], "unsupported_host");
        assert_eq!(report["hostSupported"], false);
        assert_eq!(report["hostPrerequisite"], error.message);
        assert_eq!(report["downloadBytes"], 0);
        assert_eq!(report["missing"], json!([]));
        assert_eq!(report["capabilities"]["bundle"]["available"], false);
        let capabilities = capabilities_for_session(host, engine, || {
            panic!("An unsupported host does not need a console check")
        });
        assert_eq!(capabilities["lifecycle"]["available"], false);
    }
}

#[test]
fn unrecognized_host_refuses_all_engines_without_preparing_a_bundle() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        bundle_host_for(None).err().unwrap().code,
        "HOST_UNAVAILABLE"
    );
    for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
        let report = doctor_at(None, root.path(), engine, true).unwrap();
        assert_eq!(report["state"], "unsupported_host");
        assert_eq!(report["hostSupported"], false);
        assert_eq!(report["downloadBytes"], 0);
        assert_eq!(report["missing"], json!([]));
        assert_eq!(report["capabilities"]["lifecycle"]["available"], false);
    }
    assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
}

#[test]
fn linux_doctor_admits_production_engines_without_preparing_them() {
    let root = tempfile::tempdir().unwrap();
    for (linux, label, platform) in [
        (Linux::Ubuntu22, "linux-x64-ubuntu22.04", "ubuntu22.04-x64"),
        (Linux::Ubuntu24, "linux-x64-ubuntu24.04", "ubuntu24.04-x64"),
        (Linux::Ubuntu26, "linux-x64-ubuntu26.04", "ubuntu26.04-x64"),
    ] {
        let host = Host::LinuxX64(linux);
        assert_eq!(host.playwright_platform(), Some(platform));
        for engine in [Engine::Chrome, Engine::Firefox, Engine::Webkit] {
            let report = doctor_at(Some(host), root.path(), engine, true).unwrap();
            assert_eq!(report["hostSupported"], true);
            assert_eq!(report["state"], "not_prepared");
            assert_eq!(report["capabilities"]["lifecycle"]["available"], true);
            assert_eq!(report["capabilities"]["host"], label);
            assert!(report["downloadBytes"].as_u64().unwrap() > 0);
            assert!(std::fs::read_dir(root.path()).unwrap().next().is_none());
        }
        assert!(supported_host(Some(host), Engine::Chromium).is_none());
    }
}

#[tokio::test]
#[cfg(feature = "acceptance-downloads")]
async fn private_downloads_publish_and_reuse_both_browser_bundles() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("private");
    let (firefox, webkit) = tokio::try_join!(
        prepare_in(&root, Engine::Firefox, |_| {}, true),
        prepare_in(&root, Engine::Webkit, |_| {}, true)
    )
    .unwrap();
    assert!(matches_node_identity(&firefox));
    assert!(matches_node_identity(&webkit));
    // Existing complete installations run through full integrity validation
    // without invoking curl; the same routine supports offline reuse.
    prepare_in(&root, Engine::Firefox, |_| {}, false)
        .await
        .unwrap();
    prepare_in(&root, Engine::Webkit, |_| {}, false)
        .await
        .unwrap();
}
