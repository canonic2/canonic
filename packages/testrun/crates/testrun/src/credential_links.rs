//! Project suggestions. Authentication, profile and destination authority
//! are held separately by the test host.
use canonic_connection_kit::providers::shared::ProviderSource;
use serde::Deserialize;
use std::{collections::BTreeMap, io::Read, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Links {
    #[serde(default)]
    pub connections: BTreeMap<String, ProviderSource>,
    #[serde(default)]
    pub logins: BTreeMap<String, Login>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Login {
    pub origin: String,
    pub username: Option<ProviderSource>,
    pub password: ProviderSource,
    pub otp: Option<ProviderSource>,
}

impl Links {
    // Never pass parser errors or repository-controlled field names to an agent.
    pub fn read(root: &Path) -> Option<Self> {
        let path = root.join("testrun.credentials.yml");
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 65536 {
            return None;
        }
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(65537)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 65536 {
            return None;
        }
        let data: Self = serde_saphyr::from_str(&text).ok()?;
        (data.connections.len() + data.logins.len() <= 256).then_some(data)
    }
}
