//! Live activation through the host's own service manager: launchd, a systemd
//! user manager or Task Scheduler. Each run creates one uniquely named
//! registration for a test-owned root and removes it, also when it fails.

use super::fixtures::*;
use canonic_supervisor_kit::{client, launch::Service};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// Run a service manager's tool and report whether it succeeded.
fn tool(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// One on-demand registration of `fixtures::entry` as a manager.
struct Registration {
    name: String,
    file: PathBuf,
}

#[cfg(target_os = "macos")]
impl Registration {
    fn domain() -> String {
        format!("gui/{}", nix::unistd::geteuid())
    }
    fn target(&self) -> String {
        format!("{}/{}", Self::domain(), self.name)
    }
    fn add(folder: &Path, root: &Path) -> Self {
        let name = format!("com.example.acme.supervisor-kit-{}", std::process::id());
        let registration = Self {
            file: folder.join(format!("{name}.plist")),
            name,
        };
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{}</string>
<key>ProgramArguments</key><array>
<string>{}</string><string>--exact</string><string>fixtures::entry</string><string>--nocapture</string>
</array>
<key>EnvironmentVariables</key><dict>
<key>ACME_ROOT</key><string>{}</string><key>ACME_MODE</key><string>manager</string>
</dict>
</dict></plist>
"#,
            registration.name,
            std::env::current_exe().unwrap().display(),
            root.display()
        );
        std::fs::write(&registration.file, plist).unwrap();
        let file = registration.file.to_str().unwrap();
        assert!(tool(
            "/bin/launchctl",
            &["bootstrap", &Self::domain(), file]
        ));
        registration
    }
    fn service(&self) -> Service {
        Service::Launchd(self.target())
    }
    fn exists(&self) -> bool {
        tool("/bin/launchctl", &["print", &self.target()])
    }
    fn remove(&self) {
        tool("/bin/launchctl", &["bootout", &self.target()]);
    }
}

#[cfg(target_os = "linux")]
impl Registration {
    fn add(_: &Path, root: &Path) -> Self {
        let name = format!("acme-supervisor-kit-{}.service", std::process::id());
        // The runtime unit folder never outlives the login session.
        let folder = PathBuf::from(format!("/run/user/{}/systemd/user", nix::unistd::geteuid()));
        std::fs::create_dir_all(&folder).unwrap();
        let registration = Self {
            file: folder.join(&name),
            name,
        };
        let unit = format!(
            "[Service]\nExecStart=\"{}\" --exact fixtures::entry --nocapture\nEnvironment=\"ACME_ROOT={}\" ACME_MODE=manager\n",
            std::env::current_exe().unwrap().display(),
            root.display()
        );
        std::fs::write(&registration.file, unit).unwrap();
        assert!(tool("/usr/bin/systemctl", &["--user", "daemon-reload"]));
        registration
    }
    fn service(&self) -> Service {
        Service::Systemd(self.name.clone())
    }
    fn exists(&self) -> bool {
        tool("/usr/bin/systemctl", &["--user", "cat", &self.name])
    }
    fn remove(&self) {
        tool("/usr/bin/systemctl", &["--user", "stop", &self.name]);
        let _ = std::fs::remove_file(&self.file);
        tool("/usr/bin/systemctl", &["--user", "daemon-reload"]);
    }
}

#[cfg(windows)]
impl Registration {
    fn add(folder: &Path, root: &Path) -> Self {
        // A task carries no environment, so a script supplies the fixture's.
        let registration = Self {
            name: format!("AcmeSupervisorKit-{}", std::process::id()),
            file: folder.join("acme-manager.cmd"),
        };
        let script = format!(
            "@set \"ACME_ROOT={}\"\r\n@set \"ACME_MODE=manager\"\r\n@\"{}\" --exact fixtures::entry --nocapture\r\n",
            root.display(),
            std::env::current_exe().unwrap().display()
        );
        std::fs::write(&registration.file, script).unwrap();
        let action = format!("\"{}\"", registration.file.display());
        // The trigger never fires during a run. An elevated client needs an
        // elevated task: a medium one cannot identify its peer across logons.
        let level = if super::windows_integrity::label() == "High" {
            "HIGHEST"
        } else {
            "LIMITED"
        };
        assert!(tool(
            "schtasks.exe",
            &[
                "/Create",
                "/TN",
                &registration.name,
                "/TR",
                &action,
                "/SC",
                "ONEVENT",
                "/EC",
                "Application",
                "/MO",
                "*[System/EventID=65535]",
                "/RL",
                level,
            ]
        ));
        registration
    }
    fn service(&self) -> Service {
        Service::ScheduledTask(self.name.clone())
    }
    fn exists(&self) -> bool {
        tool("schtasks.exe", &["/Query", "/TN", &self.name])
    }
    fn remove(&self) {
        tool("schtasks.exe", &["/End", "/TN", &self.name]);
        tool("schtasks.exe", &["/Delete", "/F", "/TN", &self.name]);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.remove();
    }
}

#[test]
#[ignore = "creates a real registration with this login's service manager"]
fn registered_service_starts_a_ready_manager_and_leaves_no_registration() {
    let (temp, root) = root();
    root.prepare().unwrap();
    let registration = Registration::add(temp.path(), root.path());
    assert!(registration.exists());
    assert!(
        client::connect(&root, None, &options()).is_err(),
        "registering alone must not start the manager"
    );
    let options = client::Options {
        readiness: Duration::from_secs(20),
        ..options()
    };
    let manager = client::connect(&root, Some(&registration.service()), &options).unwrap();
    // The fixture's identity names its process, so this one is not ours.
    assert_ne!(manager.manager_id, identity().manager_id);
    stop(&root, "drain");
    // Draining is acknowledged before the manager releases its lease.
    wait(|| (!root.leased().unwrap()).then_some(()));
    registration.remove();
    wait(|| (!registration.exists()).then_some(()));
}
