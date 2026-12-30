use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn successful_exit_without_publication_is_not_an_update() -> Result<()> {
    let update = Update::new("hub", "1.0.0", false, true)?;
    let mut shell = Command::new("/bin/sh");
    shell.args([
        "-c",
        "echo release 2.0.0; read -r decision; echo installing",
    ]);
    let error = execute(&mut shell, &update).unwrap_err();
    assert!(error.to_string().contains("did not confirm"));
    Ok(())
}

// The only substitute is the network. Exercise the embedded shell, its
// real manifest validation, the decision pipe and the install lock.
fn fixture(product: &str) -> Result<(tempfile::TempDir, Command)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let platform = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else {
        "unknown-linux-gnu"
    };
    let target = format!("x86_64-{platform}");
    let url = format!(
        "canonic2/canonic/releases/download/{product}/v2.0.0/{product}-2.0.0-{target}.tar.gz"
    );
    let curl = r#"#!/bin/sh
case "$*" in
  *install-manifest.txt) printf '%s %064d https://%s/%s\n' "$TARGET" 0 "$HOST_NAME" "$ARCHIVE";;
  *) touch "$HOME/downloaded"
     while [ "$#" -gt 0 ]; do
       if [ "$1" = -o ]; then echo corrupt >"$2"; exit; fi
       shift
     done
     exit 1;;
esac
"#;
    for (name, body) in [
        (
            "uname",
            "#!/bin/sh\nif [ \"$1\" = -m ]; then echo x86_64; else /usr/bin/uname -s; fi\n",
        ),
        ("sysctl", "#!/bin/sh\necho 0\n"),
        ("curl", curl),
    ] {
        let path = root.join(name);
        fs::write(&path, body)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let mut cmd = command(product);
    cmd.env_clear()
        .env("HOME", root)
        .env("HOST_NAME", "github.com")
        .env("TARGET", target)
        .env("ARCHIVE", url)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin:/usr/sbin", root.display()),
        );
    Ok((dir, cmd))
}

#[test]
fn checks_and_current_versions_stop_before_download_or_install() -> Result<()> {
    for product in ["workbench", "shield", "hub", "testrun"] {
        let (root, mut cmd) = fixture(product)?;
        for (current, check) in [("1.0.0", true), ("2.0.0", false), ("3.0.0", false)] {
            let update = Update::new(product, current, check, true)?;
            assert_eq!(execute(&mut cmd, &update)?.to_string(), "2.0.0");
        }
        assert!(!root.path().join("downloaded").exists());
        assert!(!root.path().join(".local").exists());
    }
    Ok(())
}

#[test]
fn foreign_manifest_url_cannot_start_a_download() -> Result<()> {
    let (root, mut cmd) = fixture("hub")?;
    cmd.env("HOST_NAME", "example.com");
    let error = execute(&mut cmd, &Update::new("hub", "1.0.0", false, true)?).unwrap_err();
    assert!(
        error.to_string().contains("Unexpected archive location"),
        "{error}"
    );
    assert!(!root.path().join("downloaded").exists());
    Ok(())
}

#[test]
fn foreign_launcher_and_corrupt_archive_leave_the_command_intact() -> Result<()> {
    let (root, mut cmd) = fixture("shield")?;
    let bin = root.path().join(".local/bin");
    fs::create_dir_all(&bin)?;
    let installed = bin.join("shield");
    fs::write(&installed, "original")?;
    let update = Update::new("shield", "1.0.0", false, true)?;
    cmd.env("CANONIC_UPDATE_EXE", root.path().join("other"));
    assert!(execute(&mut cmd, &update).is_err());
    assert!(!root.path().join("downloaded").exists());
    cmd.env("CANONIC_UPDATE_EXE", &installed);
    let error = execute(&mut cmd, &update).unwrap_err();
    assert!(error.to_string().contains("SHA-256"), "{error}");
    assert_eq!(fs::read_to_string(installed)?, "original");
    assert!(
        !root
            .path()
            .join(".local/share/shield/releases/.install-lock")
            .exists()
    );
    Ok(())
}
