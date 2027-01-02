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
            Self::Roboform => {
                "In Chrome, open RoboForm, choose the matching login and approve filling."
            }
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

impl Browser<'_> {
    fn command(&self, provider: Mediator, url: &Url) -> Result<Command, Error> {
        match (self, provider) {
            #[cfg(target_os = "macos")]
            (Self::Safari, Mediator::ApplePasswords) => {
                let mut cmd = Command::new("/usr/bin/open");
                cmd.args(["-b", "com.apple.Safari", url.as_str()]);
                Ok(cmd)
            }
            (
                Self::Chrome {
                    executable,
                    user_data,
                },
                Mediator::GooglePasswordManager | Mediator::Roboform,
            ) if executable.is_absolute()
                && user_data.is_absolute()
                && executable.is_file()
                && user_data.is_dir() =>
            {
                let mut cmd = Command::new(executable);
                let mut profile = OsString::from("--user-data-dir=");
                profile.push(user_data);
                cmd.arg(profile)
                    .args(["--new-window", "--disable-logging", url.as_str()]);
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
            if provider == Mediator::ApplePasswords {
                assert!(browser.command(provider, &url).is_err());
                #[cfg(target_os = "macos")]
                assert!(Browser::Safari.command(provider, &url).is_ok());
                continue;
            }
            assert!(browser.command(provider, &url).is_ok());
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
