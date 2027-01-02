//! Runs one bundled Java helper on a device and removes it afterwards.
use super::{Android, adb::validate_serial};
use crate::{error::Result, process};
use sha2::{Digest, Sha256};
use std::time::Duration;

/// A helper's package under `io.canonic.testrun`, and its compiled `Main`.
pub(super) struct Helper {
    pub name: &'static str,
    pub dex: &'static [u8],
    /// Let the helper end by itself when the connection closes, because stopping it
    /// halfway would leave a button or finger down. It has its own time limit.
    pub finishes: bool,
}

impl Android {
    /// The helper reads `request` from its input and replies on its output.
    pub(super) async fn helper(
        &self,
        serial: &str,
        helper: &Helper,
        mode: &str,
        request: &[u8],
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        validate_serial(serial)?;
        let owner = format!("testrun-{}-{}", helper.name, uuid::Uuid::new_v4().simple());
        let digest = crate::hex::encode(&Sha256::digest(helper.dex));
        let script = command(&owner, helper, &digest, mode);
        let mut input = helper.dex.to_vec();
        input.extend_from_slice(request);
        let output = process::run_input(
            &self.adb,
            &["-s", serial, "shell", "-T", &script],
            &input,
            timeout,
            max_bytes,
        )
        .await?;
        Ok(output.bytes)
    }
}

/// Generated nonce, byte count and digest only: no caller text enters shell code.
fn command(owner: &str, helper: &Helper, digest: &str, mode: &str) -> String {
    let (name, bytes) = (helper.name, helper.dex.len());
    let end = if helper.finishes {
        r#"[ -z "$child" ] || wait "$child" 2>/dev/null || :"#.to_owned()
    } else {
        format!(
            r#"if [ -n "$child" ] && [ -d /proc/$child ]; then
    owner=$(tr '\000' '\n' < /proc/$child/cmdline | head -n 1)
    [ "$owner" = '{owner}' ] || return 1
    kill -KILL "$child" || return 1
    wait "$child" 2>/dev/null || :
  fi"#
        )
    };
    format!(
        r#"umask 077
dir=/data/local/tmp/{owner}
mkdir "$dir" || exit 1
child=
cleanup() {{
  {end}
  rm -f "$dir/{name}.dex" && rmdir "$dir"
}}
trap 'cleanup || exit 125' EXIT
trap 'exit 143' HUP INT TERM
dd bs=1 count={bytes} of="$dir/{name}.dex" 2>/dev/null || exit 1
[ "$(sha256sum "$dir/{name}.dex" | cut -d ' ' -f 1)" = '{digest}' ] || exit 1
chmod 400 "$dir/{name}.dex" || exit 1
export CLASSPATH="$dir/{name}.dex"
exec 3<&0
app_process / --nice-name={owner} io.canonic.testrun.{name}.Main {mode} <&3 &
exec 3<&-
child=$!
wait "$child"
status=$?
child=
exit "$status"
"#
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::Path};

    const DEX: &[u8] = b"owned fixture dex";

    /// The script for a device whose `app_process` is `source`, inside `directory`.
    fn script(directory: &Path, finishes: bool, source: &str) -> String {
        let digest = crate::hex::encode(&Sha256::digest(DEX));
        let sum = format!("#!/bin/sh\nprintf '%s  ignored\\n' '{digest}'\n");
        for (name, source) in [("sha256sum", sum.as_str()), ("app_process", source)] {
            let path = directory.join(name);
            std::fs::write(&path, source).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let helper = Helper {
            name: "focus",
            dex: DEX,
            finishes,
        };
        let directory = directory.to_str().unwrap();
        let script =
            command("owned", &helper, &digest, "replace").replace("/data/local/tmp", directory);
        format!("PATH='{directory}':/usr/bin:/bin\n{script}")
    }

    #[tokio::test]
    async fn private_request_survives_dex_framing_and_background_process_stdin() {
        let directory = tempfile::tempdir().unwrap();
        let request = br#"{"text":"Acme private request","index":1}"#;
        let script = script(
            directory.path(),
            false,
            "#!/bin/sh\ncat > \"$(dirname \"$0\")/received\"\nprintf '{\"version\":1,\"completed\":true}'\n",
        );
        let mut input = DEX.to_vec();
        input.extend_from_slice(request);
        let result = process::run_input(
            "/bin/sh",
            &["-c", &script],
            &input,
            Duration::from_secs(3),
            4096,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(directory.path().join("received")).unwrap(),
            request
        );
        assert_eq!(result.bytes, br#"{"version":1,"completed":true}"#);
        assert!(!directory.path().join("owned").exists());
    }

    #[test]
    fn a_helper_that_holds_a_button_finishes_after_the_connection_closes() {
        use std::{io::Write, process::Command, process::Stdio};
        let directory = tempfile::tempdir().unwrap();
        let script = script(
            directory.path(),
            true,
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\n: > pressed\nsleep 1\n: > released\n",
        );
        let mut shell = Command::new("/bin/sh")
            .args(["-c", &script])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        shell.stdin.take().unwrap().write_all(DEX).unwrap();
        let pressed = directory.path().join("pressed");
        let waiting = std::time::Instant::now();
        while !pressed.exists() && waiting.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let hangup = Command::new("/bin/kill")
            .args(["-HUP", &shell.id().to_string()])
            .status()
            .unwrap();
        assert!(hangup.success());
        assert_eq!(shell.wait().unwrap().code(), Some(143));
        assert!(directory.path().join("released").exists());
        assert!(!directory.path().join("owned").exists());
    }
}
