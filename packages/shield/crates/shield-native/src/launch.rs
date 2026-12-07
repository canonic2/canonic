//! One exact launch image shared by policy, approval and the native spawner.
use super::Error;
use crate::policy;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveLaunch {
    version: u8,
    request: policy::Request,
    environment: BTreeMap<String, String>,
}
impl EffectiveLaunch {
    /// Prepare the literal argv and environment that the native spawner will use.
    ///
    /// # Errors
    /// Returns an error when the requested launch or its environment is unsupported.
    pub fn prepare(submitted: &policy::Request) -> Result<Self, Error> {
        #[cfg(windows)]
        let supported = super::windows_binding::supported(submitted)
            || super::windows_git::application_directory(submitted).is_some()
                && super::git::supported(submitted);
        #[cfg(not(windows))]
        let supported = super::supported(submitted);
        if !supported {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            version: 1,
            request: super::launch_request(submitted),
            environment: environment(submitted)?,
        })
    }
    #[must_use]
    pub fn request(&self) -> &policy::Request {
        &self.request
    }
    #[must_use]
    pub fn environment(&self) -> &BTreeMap<String, String> {
        &self.environment
    }
    #[must_use]
    pub fn matches(&self, submitted: &policy::Request) -> bool {
        Self::prepare(submitted).is_ok_and(|expected| {
            serde_json::to_value(expected).ok() == serde_json::to_value(self).ok()
        })
    }
    #[cfg(test)]
    pub(super) fn process_fixture(request: &policy::Request) -> Result<Self, Error> {
        Ok(Self {
            version: 1,
            request: request.clone(),
            environment: environment(request)?,
        })
    }
}

#[cfg(windows)]
fn environment(request: &policy::Request) -> Result<BTreeMap<String, String>, Error> {
    super::windows_binding::environment_for(request)
}

#[cfg(not(windows))]
fn environment(request: &policy::Request) -> Result<BTreeMap<String, String>, Error> {
    let mut values = BTreeMap::from([("LC_ALL".into(), "C".into())]);
    if request.executable == super::git::EXECUTABLE {
        values.extend(
            [
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_SYSTEM", "/dev/null"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_ATTR_NOSYSTEM", "1"),
                (
                    "GIT_ATTR_SOURCE",
                    "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
                ),
            ]
            .map(|(key, value)| (key.into(), value.into())),
        );
        values.insert(
            "GIT_DIR".into(),
            std::path::Path::new(&request.project)
                .join(".git")
                .to_str()
                .ok_or(Error::Unsupported)?
                .into(),
        );
        values.insert("GIT_WORK_TREE".into(), request.project.clone());
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altered_launch_arguments_or_environment_cannot_keep_the_binding() {
        let project = shield_test_support::absolute("/workspace/acme").into_owned();
        #[cfg(not(windows))]
        let (executable, arguments) = ("/bin/echo".to_owned(), vec!["Acme text".into()]);
        #[cfg(windows)]
        let (executable, arguments) = (
            std::path::PathBuf::from(winsafe::GetSystemDirectory().unwrap())
                .join("timeout.exe")
                .to_str()
                .unwrap()
                .to_owned(),
            vec!["/t".into(), "0".into(), "/nobreak".into()],
        );
        let submitted = policy::Request {
            executable,
            arguments,
            cwd: project.clone(),
            project,
        };
        let launch = EffectiveLaunch::prepare(&submitted).unwrap();
        assert!(launch.matches(&submitted));
        let mut changed = launch.clone();
        changed.request.arguments.push("extra".into());
        assert!(!changed.matches(&submitted));
        let mut changed = launch.clone();
        changed.environment.insert("PATH".into(), ".".into());
        assert!(!changed.matches(&submitted));
        let mut changed = launch;
        changed.version = 0;
        assert!(!changed.matches(&submitted));
    }
}
