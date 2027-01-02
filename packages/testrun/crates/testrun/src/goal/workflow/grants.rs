//! Bind only a test host's explicit grant to a checked-in selector. Validation
//! performs no vendor I/O. Resolve on a blocking worker only for an actual run.
use super::{Account, Memory, Secret};
use crate::credential_links::Links;
use crate::goal::arguments::Mask;
use canonic_connection_kit::providers::{Profile, Provider};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    alias: String,
    project: PathBuf,
    home: PathBuf,
    provider: Provider,
}

pub(in crate::goal) struct Pending {
    memory: Arc<Memory>,
    links: Option<Links>,
    sources: Vec<(Account, Grant)>,
}

impl Pending {
    pub(super) fn new(memory: Arc<Memory>) -> Self {
        Self {
            memory,
            links: None,
            sources: Vec::new(),
        }
    }

    pub(in crate::goal) fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub(super) fn stage(
        &mut self,
        root: &Path,
        alias: &str,
        account: Account,
        mut grant: Grant,
    ) -> Option<()> {
        if alias != grant.alias || !grant.project.is_absolute() || !grant.home.is_absolute() {
            return None;
        }
        let project = root.canonicalize().ok()?;
        grant.home = grant.home.canonicalize().ok()?;
        if !grant.home.is_dir()
            || grant.home.starts_with(&project)
            || grant.project.canonicalize().ok()? != project
        {
            return None;
        }
        if self.links.is_none() {
            self.links = Some(Links::read(root)?);
        }
        let source = self.links.as_ref()?.connections.get(alias)?;
        if !source.matches(&grant.provider) {
            return None;
        }
        self.sources.push((account, grant));
        Some(())
    }

    pub(in crate::goal) async fn resolve(
        &mut self,
        mask: &mut Mask,
        deadline: Instant,
    ) -> Option<()> {
        let sources = std::mem::take(&mut self.sources);
        let worker = tokio::task::spawn_blocking(move || {
            let mut tokens = Vec::new();
            for (account, grant) in sources {
                let host = Profile {
                    home: grant.home,
                    service: "canonic-testrun-credentials".into(),
                };
                let mut token = grant.provider.resolve(&host, deadline).ok()?;
                tokens.push((
                    account,
                    Secret {
                        access_token: std::mem::take(&mut *token),
                        refresh_token: None,
                        client_secret: None,
                    },
                ));
            }
            Some(tokens)
        });
        let tokens = tokio::time::timeout_at(deadline.into(), worker)
            .await
            .ok()?
            .ok()??;
        if Instant::now() >= deadline {
            return None;
        }
        mask.include(tokens.iter().map(|(_, token)| &token.access_token));
        for (account, token) in tokens {
            account.connect(self.memory.as_ref(), &token).ok()?;
        }
        Some(())
    }
}
