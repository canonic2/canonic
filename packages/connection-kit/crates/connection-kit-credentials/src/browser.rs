//! User-mediated `AutoFill` on the controller's isolated desktop. No DOM access,
//! extension messaging, remote debugging, clipboard operations or screenshots.
use super::{Credential, Error, Grant, Mediator, Use};
use std::{
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};
pub use url::Url;

/// Trusted installations on the controller. The Chrome profile must already
/// be provisioned for the selected account and extension.
pub enum Browser<'a> {
    Safari,
    /// Dedicated profile provisioned with the `RoboForm` extension.
    Firefox {
        executable: &'a Path,
        profile: &'a Path,
    },
    Chrome {
        executable: &'a Path,
        user_data: &'a Path,
    },
}

impl Mediator {
    /// Display this on the trusted desktop before asking the user to continue.
    #[must_use]
    pub fn instructions(self) -> &'static str {
        match self {
            Self::ApplePasswords => {
                "In Safari, choose the saved login from Passwords and approve AutoFill."
            }
            Self::GooglePasswordManager => {
                "In Chrome, select the saved Google Password Manager login and approve filling."
            }
            Self::Roboform => "Open RoboForm, choose the matching login and approve filling.",
        }
    }
}

fn destination(
    grant: &Grant,
    principal: &str,
    url: &Url,
    deadline: Instant,
) -> Result<Mediator, Error> {
    let Credential::Mediated { provider } = &grant.binding.credential else {
        return Err(Error::Denied);
    };
    if url.scheme() != "https"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Denied);
    }
    if Instant::now() >= deadline {
        return Err(Error::Expired);
    }
    grant.check(
        principal,
        &Use::SignIn {
            origin: url.origin().ascii_serialization(),
        },
    )?;
    Ok(*provider)
}

/// The controller supplies a fresh, server-verified identity for this exact
/// login attempt. An open window or a visible page is insufficient.
pub struct Verification<'a> {
    pub login: &'a Url,
    pub expected_identity: &'a str,
    pub deadline: Instant,
}

impl Verification<'_> {
    fn confirm(
        &self,
        grant: &Grant,
        principal: &str,
        verify: impl FnOnce(&str, Instant) -> Option<String>,
    ) -> Result<super::remote::Outcome, Error> {
        destination(grant, principal, self.login, self.deadline)?;
        let origin = self.login.origin().ascii_serialization();
        let actual = verify(&origin, self.deadline.min(grant.expires));
        destination(grant, principal, self.login, self.deadline)?;
        match actual.as_deref() {
            Some(value) if !value.is_empty() && value == self.expected_identity => {
                Ok(super::remote::Outcome::SignedIn)
            }
            None => Ok(super::remote::Outcome::AwaitingUser),
            Some(_) => Err(Error::Denied),
        }
    }
}

fn valid_installation(executable: &Path, profile: &Path) -> bool {
    executable.is_absolute() && profile.is_absolute() && executable.is_file() && profile.is_dir()
}

fn desktop_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    for name in [
        "HOME",
        "USER",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "SystemRoot",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

impl Browser<'_> {
    /// Obtain consent and launch a mediated login. Only a matching identity
    /// from the controller's trusted completion channel can signal success.
    /// The verifier must bind its proof to this login attempt and deadline.
    /// # Errors
    /// Fails on an invalid policy, launch failure, mismatch, revocation or expiry.
    pub fn open_verified(
        &self,
        grant: &Grant,
        principal: &str,
        request: &Verification<'_>,
        consent: impl FnOnce(Mediator, &Url) -> bool,
        verify: impl FnOnce(&str, Instant) -> Option<String>,
    ) -> Result<super::remote::Outcome, Error> {
        if request.expected_identity.trim().is_empty() {
            return Err(Error::Denied);
        }
        self.open(grant, principal, request.login, request.deadline, consent)?;
        request.confirm(grant, principal, verify)
    }
    fn command(&self, provider: Mediator, url: &Url) -> Result<Command, Error> {
        match (self, provider) {
            #[cfg(target_os = "macos")]
            (Self::Safari, Mediator::ApplePasswords) => {
                let mut cmd = desktop_command(Path::new("/usr/bin/open"));
                cmd.args(["-b", "com.apple.Safari", url.as_str()]);
                Ok(cmd)
            }
            (
                Self::Chrome {
                    executable,
                    user_data,
                },
                Mediator::GooglePasswordManager | Mediator::Roboform,
            ) if valid_installation(executable, user_data) => {
                let mut cmd = desktop_command(executable);
                let mut profile = OsString::from("--user-data-dir=");
                profile.push(user_data);
                cmd.arg(profile)
                    .args(["--new-window", "--disable-logging", url.as_str()]);
                Ok(cmd)
            }
            (
                Self::Firefox {
                    executable,
                    profile,
                },
                Mediator::Roboform,
            ) if valid_installation(executable, profile) => {
                let mut cmd = desktop_command(executable);
                cmd.args(["-no-remote", "-profile"])
                    .arg(profile)
                    .args(["-new-window", url.as_str()]);
                Ok(cmd)
            }
            _ => Err(Error::Denied),
        }
    }

    /// Open a public login URL selected by the controller. The trusted local
    /// UI must confirm the displayed provider and destination. Opening a page
    /// is never evidence of a signed-in session.
    /// # Errors
    /// Refuses unapproved origins, mismatched platforms, missing consent,
    /// expired grants and launch errors.
    pub fn open(
        &self,
        grant: &Grant,
        principal: &str,
        login: &Url,
        deadline: Instant,
        consent: impl FnOnce(Mediator, &Url) -> bool,
    ) -> Result<(), Error> {
        let provider = destination(grant, principal, login, deadline)?;
        let mut command = self.command(provider, login)?;
        if !consent(provider, login) {
            return Err(Error::Denied);
        }
        destination(grant, principal, login, deadline)?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Provider("browser_unavailable"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Broker;
    use canonic_connection_kit_providers::Host;
    use std::{sync::Arc, time::Duration};

    struct NoAccess;
    impl Host for NoAccess {}

    #[cfg(unix)]
    #[test]
    fn browser_does_not_inherit_debug_environment() {
        if std::env::var_os("CK_BROWSER_TEST_CHILD").is_some() {
            assert_eq!(std::env::var("SSLKEYLOGFILE").expect("sentinel"), "fixture");
            assert!(
                desktop_command(Path::new("/bin/sh"))
                    .args([
                        "-c",
                        r#"test -z "$SSLKEYLOGFILE" && test -z "$CK_BROWSER_TEST_CHILD""#
                    ])
                    .status()
                    .expect("fixture")
                    .success()
            );
            println!("verified environment");
            return;
        }
        let result = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "browser::tests::browser_does_not_inherit_debug_environment",
                "--nocapture",
            ])
            .env("CK_BROWSER_TEST_CHILD", "1")
            .env("SSLKEYLOGFILE", "fixture")
            .output()
            .expect("fixture");
        assert!(
            result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("verified environment")
        );
    }

    fn check_firefox(fixture: &Path, home: &Path, provider: Mediator, url: &Url) {
        assert!(!valid_installation(Path::new("chrome"), home));
        assert!(!valid_installation(fixture, fixture));
        let firefox = Browser::Firefox {
            executable: fixture,
            profile: home,
        };
        let command = firefox.command(provider, url);
        assert_eq!(command.is_ok(), provider == Mediator::Roboform);
        if let Ok(command) = command {
            assert!(command.get_args().any(|arg| arg == "-no-remote"));
        }
    }

    #[test]
    fn mediated_routes_require_consent_and_recheck_authority_without_launching() {
        for provider in [
            Mediator::ApplePasswords,
            Mediator::GooglePasswordManager,
            Mediator::Roboform,
        ] {
            let mut broker = Broker::new(Arc::new(NoAccess));
            let purpose = Use::SignIn {
                origin: "https://example.com".to_owned(),
            };
            broker
                .bind("login", Credential::Mediated { provider }, purpose)
                .expect("binding");
            let until = Instant::now() + Duration::from_secs(20);
            let grant = broker.delegate("login", "qa", until).expect("grant");
            for invalid in [
                "https://example.com.attacker.invalid/",
                "https://example.com/?token=test",
                "https://example.com/#test",
                "https://user@example.com/",
            ] {
                let url = Url::parse(invalid).expect("url");
                assert!(destination(&grant, "qa", &url, until).is_err());
            }
            let url = Url::parse("https://example.com/signin").expect("url");
            assert_eq!(
                destination(&grant, "qa", &url, until).expect("mediator"),
                provider
            );
            let fixture = std::env::current_exe().expect("test");
            let home = std::env::temp_dir();
            let browser = Browser::Chrome {
                executable: &fixture,
                user_data: &home,
            };
            check_firefox(&fixture, &home, provider, &url);
            let check = Verification {
                login: &url,
                expected_identity: "qa@example.com",
                deadline: until,
            };
            assert_eq!(
                check.confirm(&grant, "qa", |_, _| None).expect("pending"),
                crate::remote::Outcome::AwaitingUser
            );
            assert!(
                check
                    .confirm(&grant, "qa", |_, _| Some("other@example.com".into()))
                    .is_err()
            );
            assert_eq!(
                check
                    .confirm(&grant, "qa", |origin, deadline| {
                        assert_eq!(origin, "https://example.com");
                        assert!(deadline <= until);
                        Some("qa@example.com".into())
                    })
                    .expect("verified"),
                crate::remote::Outcome::SignedIn
            );
            if provider == Mediator::ApplePasswords {
                assert!(browser.command(provider, &url).is_err());
                #[cfg(target_os = "macos")]
                assert!(Browser::Safari.command(provider, &url).is_ok());
                continue;
            }
            assert!(browser.command(provider, &url).is_ok());
            let proof = broker.delegate("login", "qa", until).expect("grant");
            assert!(
                check
                    .confirm(&proof, "qa", |_, _| {
                        proof.revoke();
                        Some("qa@example.com".into())
                    })
                    .is_err()
            );
            assert!(
                browser
                    .open(&grant, "qa", &url, until, |_, _| false)
                    .is_err()
            );
            assert!(
                browser
                    .open(&grant, "qa", &url, until, |_, _| {
                        grant.revoke();
                        true
                    })
                    .is_err()
            );
        }
    }
}
