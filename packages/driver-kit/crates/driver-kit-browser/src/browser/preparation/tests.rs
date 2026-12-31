//! Real archive fixtures verify extraction containment and cache corruption.
use super::*;
use manifest::Linux;
use std::io::Write;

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
fn linux_distributions_map_to_playwright_builds_without_refusal() {
    for (release, expected) in [
        ("ID=ubuntu\nVERSION_ID=\"22.04\"\n", Linux::Ubuntu22),
        ("ID=ubuntu\nVERSION_ID=\"20.04\"\n", Linux::Ubuntu22),
        ("ID=ubuntu\nVERSION_ID=\"24.04\"\n", Linux::Ubuntu24),
        ("ID=ubuntu\nVERSION_ID=\"25.10\"\n", Linux::Ubuntu24),
        ("ID=ubuntu\nVERSION_ID=\"26.04\"\n", Linux::Ubuntu26),
        ("ID=ubuntu\nVERSION_ID=\"28.04\"\n", Linux::Ubuntu26),
        ("ID=pop\nVERSION_ID=\"22.04\"\n", Linux::Ubuntu22),
        ("ID=linuxmint\nVERSION_ID=\"21.3\"\n", Linux::Ubuntu22),
        ("ID=linuxmint\nVERSION_ID=\"22\"\n", Linux::Ubuntu24),
        ("ID=debian\nVERSION_ID=\"12\"\n", Linux::Ubuntu22),
        ("ID=debian\nVERSION_ID=\"13\"\n", Linux::Ubuntu24),
        ("ID=debian\n", Linux::Ubuntu24),
        ("ID=fedora\nVERSION_ID=42\n", Linux::Ubuntu24),
        ("ID=arch\n", Linux::Ubuntu24),
        ("", Linux::Ubuntu24),
    ] {
        assert_eq!(Linux::from_os_release(release), expected, "{release}");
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
fn apple_silicon_selects_native_archives_and_executable_pins() {
    let arm = Host::macos("aarch64", 24).unwrap();
    let intel = Host::macos("x86_64", 24).unwrap();
    assert_ne!(arm.label(), intel.label());
    assert_ne!(arm.node_executable_sha256(), intel.node_executable_sha256());
    assert!(
        arm.node()
            .url
            .ends_with("node-v24.12.0-darwin-arm64.tar.gz")
    );

    for (engine, archive_name) in [
        (Engine::Chrome, "chrome-mac-arm64.zip"),
        (Engine::Firefox, "firefox-mac-arm64.zip"),
        (Engine::Webkit, "webkit-mac-15-arm64.zip"),
    ] {
        let arm_artifacts = manifest::selected(arm, engine).unwrap();
        let intel_artifacts = manifest::selected(intel, engine).unwrap();
        let browser = arm_artifacts.last().unwrap();
        let intel_browser = intel_artifacts.last().unwrap();
        assert!(browser.url.ends_with(archive_name));
        assert!(browser.entry_sha256.is_some());
        assert_ne!(browser.id, intel_browser.id);
        assert_ne!(browser.sha256, intel_browser.sha256);
        if engine != Engine::Chrome {
            assert_eq!(arm_artifacts.len(), 3);
            assert_eq!(arm_artifacts[0].id, arm.node().id);
            assert_eq!(arm_artifacts[1].id, manifest::CORE.id);
            assert!(manifest::has_dependency_marker(browser));
        }
    }
}

#[test]
fn chrome_preparation_has_no_node_or_playwright_dependency() {
    for host in [
        Host::Macos15Arm64,
        Host::Macos15X64,
        Host::LinuxX64(Linux::Ubuntu22),
        Host::LinuxX64(Linux::Ubuntu24),
        Host::LinuxX64(Linux::Ubuntu26),
        Host::WindowsX64,
    ] {
        let artifacts = manifest::selected(host, Engine::Chrome).unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].id, host.chrome().id);
        assert!(manifest::selected(host, Engine::Chromium).is_err());
    }
}

#[test]
fn windows_pins_x64_executables_and_the_shared_playwright_driver() {
    for (engine, entry) in [
        (Engine::Firefox, "firefox/firefox.exe"),
        (Engine::Webkit, "Playwright.exe"),
    ] {
        let artifacts = manifest::selected(Host::WindowsX64, engine).unwrap();
        assert_eq!(artifacts.len(), 4);
        assert_eq!(artifacts[0].entry, "node-v24.12.0-win-x64/node.exe");
        assert_eq!(artifacts[1].id, manifest::CORE.id);
        assert_eq!(artifacts[2].entry, entry);
        assert_eq!(artifacts[3].directory, "browsers/winldd-1007");
        assert_eq!(artifacts[3].entry, "PrintDeps.exe");
    }
    assert_eq!(Host::WindowsX64.chrome().entry, "chrome-win64/chrome.exe");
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

#[test]
fn linux_prepares_the_release_matched_browser_and_shared_driver() {
    for (linux, engine, entry, archive, capture) in [
        (
            Linux::Ubuntu22,
            Engine::Firefox,
            "firefox/firefox",
            "firefox-ubuntu-22.04.zip",
            Some(super::firefox_capture::ARTIFACT_UBUNTU22),
        ),
        (
            Linux::Ubuntu24,
            Engine::Firefox,
            "firefox/firefox",
            "firefox-ubuntu-24.04.zip",
            Some(super::firefox_capture::ARTIFACT),
        ),
        (
            Linux::Ubuntu26,
            Engine::Firefox,
            "firefox/firefox",
            "firefox-ubuntu-24.04.zip",
            Some(super::firefox_capture::ARTIFACT),
        ),
        (
            Linux::Ubuntu22,
            Engine::Webkit,
            "pw_run.sh",
            "webkit-ubuntu-22.04.zip",
            None,
        ),
        (
            Linux::Ubuntu24,
            Engine::Webkit,
            "pw_run.sh",
            "webkit-ubuntu-24.04.zip",
            None,
        ),
        (
            Linux::Ubuntu26,
            Engine::Webkit,
            "pw_run.sh",
            "webkit-ubuntu-26.04.zip",
            None,
        ),
    ] {
        let host = Host::LinuxX64(linux);
        let artifacts = manifest::selected(host, engine).unwrap();
        assert_eq!(artifacts.len(), 3);
        assert_eq!(artifacts[0].entry, "node-v24.12.0-linux-x64/bin/node");
        assert_eq!(artifacts[1].id, manifest::CORE.id);
        assert_eq!(artifacts[2].entry, entry);
        assert!(artifacts[2].url.ends_with(archive));
        assert!(manifest::has_dependency_marker(artifacts[2]));
        assert_eq!(
            super::firefox_capture::patches(artifacts[2]),
            capture.is_some()
        );
        assert!(
            artifacts[2]
                .directory
                .starts_with(host.browsers_directory(engine))
        );
        if let Some(capture) = capture {
            assert_eq!(artifacts[2].id, capture);
            assert_ne!(
                host.browsers_directory(engine),
                Host::Macos15X64.browsers_directory(engine)
            );
        }
    }
}

#[test]
fn dependency_validation_marker_is_optional_but_cannot_hide_bundle_mutation() {
    for engine in [Engine::Firefox, Engine::Webkit] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("contents");
        crate::artifacts::directory(&root).unwrap();
        let artifact = *manifest::selected(Host::Macos15X64, engine)
            .unwrap()
            .last()
            .unwrap();
        let file = temporary.path().join("fixture.zip");
        archive(&file, artifact.entry, b"Acme browser");
        super::archive::extract(&file, &root, true).unwrap();
        super::archive::seal(&root, artifact).unwrap();
        let marker = root.join("DEPENDENCIES_VALIDATED");
        fs::write(&marker, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o664)).unwrap();
            assert!(super::archive::verify_install(&root, artifact).is_err());
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        }
        super::archive::verify_install(&root, artifact).unwrap();
        fs::write(&marker, b"unexpected content").unwrap();
        assert!(super::archive::verify_install(&root, artifact).is_err());
        fs::remove_file(&marker).unwrap();
        #[cfg(unix)]
        {
            let outside = temporary.path().join("outside");
            fs::write(&outside, b"").unwrap();
            std::os::unix::fs::symlink(outside, &marker).unwrap();
            assert!(super::archive::verify_install(&root, artifact).is_err());
            fs::remove_file(&marker).unwrap();
        }
        super::archive::verify_install(&root, artifact).unwrap();
        fs::write(root.join(artifact.entry), b"changed").unwrap();
        assert_eq!(
            super::archive::verify_install(&root, artifact)
                .unwrap_err()
                .code,
            "BUNDLE_CORRUPT"
        );
    }
}

#[test]
fn linux_chrome_reuses_the_cache_only_with_an_empty_external_extensions_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("contents");
    crate::artifacts::directory(&root).unwrap();
    let artifact = Host::LinuxX64(Linux::Ubuntu26).chrome();
    let file = temporary.path().join("fixture.zip");
    archive(&file, artifact.entry, b"Acme browser");
    super::archive::extract(&file, &root, true).unwrap();
    super::archive::seal(&root, artifact).unwrap();

    let extensions = root.join("chrome-linux64/extensions");
    crate::artifacts::directory(&extensions).unwrap();
    super::archive::verify_install(&root, artifact).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&extensions, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(super::archive::verify_install(&root, artifact).is_err());
        fs::set_permissions(&extensions, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(extensions.join("acme.json"), b"{}").unwrap();
    assert!(super::archive::verify_install(&root, artifact).is_err());
}

fn archive(path: &Path, name: &str, bytes: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap();
}
#[test]
fn unsafe_paths_links_and_corrupt_installations_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("contents");
    crate::artifacts::directory(&root).unwrap();
    let file = temp.path().join("fixture.zip");
    archive(&file, "../escaped", b"Acme");
    assert!(super::archive::extract(&file, &root, true).is_err());
    assert!(!temp.path().join("escaped").exists());
    {
        let mut writer = zip::ZipWriter::new(fs::File::create(&file).unwrap());
        writer
            .add_symlink(
                "foreign-link",
                "../../escaped",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.finish().unwrap();
        assert!(super::archive::extract(&file, &root, true).is_err());
    }
    archive(&file, "node-v24.12.0-darwin-x64/bin/node", b"Acme");
    super::archive::extract(&file, &root, true).unwrap();
    let artifact = Artifact {
        entry_sha256: None,
        ..manifest::NODE
    };
    super::archive::seal(&root, &artifact).unwrap();
    super::archive::verify_install(&root, &artifact).unwrap();
    fs::write(root.join(artifact.entry), b"changed").unwrap();
    assert_eq!(
        super::archive::verify_install(&root, &artifact)
            .unwrap_err()
            .code,
        "BUNDLE_CORRUPT"
    );
}

#[test]
fn executable_pin_is_checked_when_sealing_and_reusing_a_receipt() {
    use sha2::{Digest, Sha256};

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("contents");
    private_tree(&root).unwrap();
    let archive_path = temporary.path().join("fixture.zip");
    let contents = b"Acme browser fixture";
    archive(&archive_path, "Acme/browser", contents);
    let fixture = fixture_artifact(&archive_path);
    let pin = crate::hex::encode(&Sha256::digest(contents));
    let wrong_pin = crate::hex::encode(&Sha256::digest(b"Other architecture"));
    let pinned = Artifact {
        // The manifest entry and the walked path can spell the same path differently.
        entry: "Acme/./browser",
        entry_sha256: Some(Box::leak(pin.into_boxed_str())),
        ..*fixture
    };
    let mismatched = Artifact {
        entry_sha256: Some(Box::leak(wrong_pin.into_boxed_str())),
        ..pinned
    };

    super::archive::verify_download(&archive_path, &pinned).unwrap();
    super::archive::extract(&archive_path, &root, true).unwrap();
    assert_eq!(
        super::archive::seal(&root, &mismatched).unwrap_err().code,
        "BUNDLE_CHECKSUM"
    );
    assert!(!root.join("verified.json").exists());
    super::archive::seal(&root, &pinned).unwrap();
    super::archive::verify_install(&root, &pinned).unwrap();
    assert_eq!(
        super::archive::verify_install(&root, &mismatched)
            .unwrap_err()
            .code,
        "BUNDLE_CORRUPT"
    );
}
#[test]
fn checksum_and_size_are_both_required_before_extraction() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("archive");
    fs::write(&path, b"Acme").unwrap();
    assert_eq!(
        super::archive::verify_download(&path, &manifest::CORE)
            .unwrap_err()
            .code,
        "BUNDLE_CHECKSUM"
    );
}

fn fixture_artifact(path: &Path) -> &'static Artifact {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path).unwrap();
    Box::leak(Box::new(Artifact {
        id: "acme-chrome-fixture",
        url: "https://example.com/acme.zip",
        sha256: Box::leak(crate::hex::encode(&Sha256::digest(&bytes)).into_boxed_str()),
        bytes: bytes.len() as u64,
        directory: "chrome-fixture",
        entry: "Acme/browser",
        entry_sha256: None,
        zip: true,
        license: "Acme fixture",
    }))
}

#[tokio::test]
async fn concurrent_preparation_publishes_once_and_offline_reuse_verifies_the_tree() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    private_tree(&root).unwrap();
    let source = temporary.path().join("fixture.zip");
    archive(&source, "Acme/browser", b"Acme browser fixture");
    let artifact = fixture_artifact(&source);
    let refused = acquire(&root, artifact, false).await.unwrap_err();
    assert_eq!(refused.code, "BROWSER_DOWNLOAD_REQUIRED");
    assert_no_incomplete_candidate(&root);
    let acquired = Arc::new(AtomicUsize::new(0));
    let download = |path: PathBuf, _: &'static Artifact| {
        let source = source.clone();
        let acquired = acquired.clone();
        async move {
            acquired.fetch_add(1, Ordering::SeqCst);
            tokio::fs::copy(source, path)
                .await
                .map_err(super::archive::io)?;
            Ok(())
        }
    };
    let (first, second) = tokio::join!(
        install_with(&root, artifact, &download),
        install_with(&root, artifact, &download)
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(acquired.load(Ordering::SeqCst), 1);
    acquire(&root, artifact, false).await.unwrap();
    install_with(&root, artifact, |_, _| async {
        panic!("Offline reuse cannot download")
    })
    .await
    .unwrap();
    fs::write(
        root.join(artifact.directory).join(artifact.entry),
        b"changed",
    )
    .unwrap();
    let error = install_with(&root, artifact, |_, _| async {
        panic!("Corruption cannot redownload over an active build")
    })
    .await
    .unwrap_err();
    assert_eq!(error.code, "BUNDLE_CORRUPT");
}

#[tokio::test]
async fn interrupted_or_failed_acquisition_never_publishes_and_can_be_retried() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("cache");
    private_tree(&root).unwrap();
    let source = temporary.path().join("fixture.zip");
    archive(&source, "Acme/browser", b"Acme browser fixture");
    let artifact = fixture_artifact(&source);
    let (entered, receiver) = tokio::sync::oneshot::channel();
    let installing = tokio::spawn({
        let root = root.clone();
        async move {
            install_with(&root, artifact, |path, _| async move {
                tokio::fs::write(path, b"partial").await.unwrap();
                entered.send(()).unwrap();
                std::future::pending::<Result<()>>().await
            })
            .await
        }
    });
    receiver.await.unwrap();
    installing.abort();
    assert!(installing.await.unwrap_err().is_cancelled());
    assert_no_incomplete_candidate(&root);
    let error = install_with(&root, artifact, |_, _| async {
        Err(Error::new(
            "BROWSER_DOWNLOAD_FAILED",
            "Acme acquisition failure",
        ))
    })
    .await
    .unwrap_err();
    assert_eq!(error.code, "BROWSER_DOWNLOAD_FAILED");
    assert_no_incomplete_candidate(&root);
    install_with(&root, artifact, |path, _| async {
        tokio::fs::copy(source, path)
            .await
            .map_err(super::archive::io)?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        root.join(artifact.directory)
            .join("verified.json")
            .is_file()
    );
}

fn assert_no_incomplete_candidate(root: &Path) {
    let remaining = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    #[cfg(unix)]
    assert!(remaining.is_empty(), "{remaining:?}");
    #[cfg(windows)]
    {
        // Windows keeps the exclusive-lock anchor so concurrent preparers
        // cannot start locking different inodes after an aborted download.
        assert_eq!(
            remaining,
            [std::ffi::OsString::from(".acme-chrome-fixture.lock")]
        );
        assert!(root.join(".acme-chrome-fixture.lock").is_file());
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

#[tokio::test]
#[cfg(all(target_os = "linux", feature = "acceptance-downloads"))]
async fn ubuntu_private_chrome_archive_publishes_and_reuses_without_node() {
    let root = tempfile::tempdir().unwrap();
    let host = bundle_host().unwrap();
    let chrome = host.chrome();
    acquire(root.path(), chrome, true).await.unwrap();
    assert!(
        root.path()
            .join(chrome.directory)
            .join(chrome.entry)
            .is_file()
    );
    install_with(root.path(), chrome, |_, _| async {
        panic!("Offline reuse cannot download Chrome")
    })
    .await
    .unwrap();
    assert!(!root.path().join(host.node().directory).exists());
    assert!(!root.path().join(manifest::CORE.directory).exists());
}
