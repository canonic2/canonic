//! User-initiated CLI updates. Hosts own command routing and their JSON envelope.
mod installer;
mod progress;

use anyhow::{Result, ensure};
use progress::Progress;
pub use progress::Stage;
pub use semver::Version;
use serde_json::{Value, json};

/// Run the embedded installer for a product on the public release channel.
pub fn hosted(product: &'static str, current: &str, check: bool, json: bool) -> Result<Value> {
    ensure!(
        matches!(product, "hub" | "shield" | "workbench" | "testrun"),
        "unsupported product"
    );
    let update = Update::new(product, current, check, json)?;
    let version = installer::run(&update)?;
    Ok(update.finish(&version))
}

/// One explicit update. A product with its own release channel supplies its
/// own discovery and installation, using the same decision and presentation.
pub struct Update {
    product: &'static str,
    current: Version,
    check: bool,
    progress: Progress,
}

impl Update {
    pub fn new(product: &'static str, current: &str, check: bool, json: bool) -> Result<Self> {
        let current = Version::parse(current)?;
        let progress = Progress::new(json);
        progress.show(product, Stage::Checking);
        Ok(Self {
            product,
            current,
            check,
            progress,
        })
    }

    /// A release must be a stable version. Build metadata has no precedence.
    pub fn should_install(&self, version: &Version) -> bool {
        !self.check && self.newer(version)
    }

    fn newer(&self, version: &Version) -> bool {
        version.pre.is_empty()
            && version.build.is_empty()
            && version.cmp_precedence(&self.current).is_gt()
    }

    pub fn stage(&self, stage: Stage) {
        self.progress.show(self.product, stage);
    }

    /// Call only after a successful check or a completed installation.
    pub fn finish(&self, version: &Version) -> Value {
        let status = match (self.newer(version), self.check) {
            (true, false) => "updated",
            (true, true) => "available",
            (false, _) => "current",
        };
        self.stage(Stage::Done);
        json!({
            "product":self.product, "status":status,
            "current":self.current.to_string(), "latest":version.to_string()
        })
    }
}

/// Plain result for the host's normal output path.
#[must_use]
pub fn human(data: &Value) -> String {
    let text = |key: &str| data[key].as_str().unwrap_or_default();
    let (product, current, latest) = (text("product"), text("current"), text("latest"));
    match text("status") {
        "updated" => {
            let next = if cfg!(windows) {
                " Open a new terminal to use it."
            } else {
                ""
            };
            format!("Updated {product} from {current} to {latest}.{next}\n")
        }
        "available" => format!(
            "{product} {latest} is available. Run `{product} update` to update from {current}.\n"
        ),
        _ => format!("{product} {current} is up to date.\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_stable_releases_replace_the_running_version() {
        for (current, latest, check, status) in [
            ("1.2.0", "1.10.0", false, "updated"),
            ("1.2.0", "1.10.0", true, "available"),
            ("1.2.0", "1.2.0", false, "current"),
            ("1.2.0", "1.3.0-rc.1", false, "current"),
            ("1.3.0-dev.1", "1.2.0", false, "current"),
            ("1.3.0-dev.1", "1.3.0", false, "updated"),
        ] {
            let update = Update::new("hub", current, check, true).unwrap();
            let latest = Version::parse(latest).unwrap();
            assert_eq!(update.should_install(&latest), status == "updated");
            assert_eq!(update.finish(&latest)["status"], status);
        }
    }
}
