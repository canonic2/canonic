//! Route a Hub definition through source authoring and owned publication.

use super::{Location, Switch};
use crate::integrations::{
    agent_config::{
        self, Error, commands, discovery,
        layout::Scope,
        model::{Auth, Connection, HttpUrl},
        publication::{self, Environment, projection::Selection},
        resolve::{self, Effective, Server},
        sources::Snapshot,
    },
    agent_setup,
    mcp_options::AuthSetup,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

pub(super) fn load(location: &Location, marker: Option<&Path>) -> Result<Option<Effective>> {
    let root = match location.scope {
        agent_setup::Scope::Project => discovery::discover(&location.dir, true, marker),
        agent_setup::Scope::User => {
            ensure!(
                marker.is_none(),
                "--scope user uses ~/.hub/config.yml; omit --agent-config"
            );
            discovery::user_root_at(location.dir.canonicalize()?)
        }
    };
    match root {
        Ok(root) => Ok(Some(
            commands::choose(&root, None, None, agent_setup::detection::installed)?.effective,
        )),
        Err(Error::NotConfigured { .. } | Error::Incomplete { .. }) if marker.is_none() => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn server<'a>(effective: &'a Effective, key: &str) -> Result<Option<&'a Server>> {
    if let Some(server) = effective.servers.get(key) {
        return Ok(Some(server));
    }
    let mut matches = effective.servers.values().filter(|server| {
        server
            .targets
            .value
            .values()
            .any(|target| target.alias.as_deref() == Some(key))
    });
    let found = matches.next();
    ensure!(
        matches.next().is_none(),
        "The alias {key} names several definitions; use a definition ID"
    );
    Ok(found)
}

pub(super) fn candidates(effective: &Effective, switch: Switch) -> impl Iterator<Item = &Server> {
    effective.servers.values().filter(move |server| {
        server.activation == resolve::Activation::Active && matches!(&server.connection, Connection::Http(http)
            if matches!(http.url, HttpUrl::Literal(_)) && matches!((&http.auth, switch),
                (Auth::None | Auth::NativeOAuth { .. }, Switch::ToHub) | (Auth::HubOAuth { .. }, Switch::ToNative)))
    })
}

pub(super) struct Plan {
    snapshot: Snapshot,
    publication: publication::Plan,
    source: Option<PathBuf>,
    changed: bool,
    report: Value,
    review: String,
    environment: Environment,
}

impl Plan {
    pub(super) fn prepare(
        effective: &Effective,
        server: &Server,
        args: &AuthSetup,
        switch: Switch,
    ) -> Result<Self> {
        let environment = Environment::native()?;
        let configured = &server.agents.effective;
        ensure!(
            server.activation == resolve::Activation::Active,
            "{} has no active agent selection; enable it and choose its agents in setup first",
            server.id
        );
        ensure!(
            args.agent
                .iter()
                .all(|agent| configured.iter().any(|host| host == agent.name())),
            "{} is not configured for a selected agent",
            server.id
        );
        ensure!(
            args.agent.is_empty()
                || configured
                    .iter()
                    .all(|host| args.agent.iter().any(|agent| agent.name() == host)),
            "{} uses one login owner for {}; omit --agent to change its definition for all of them",
            server.id,
            configured.join(", ")
        );

        let Connection::Http(http) = &server.connection else {
            bail!(
                "{} is a stdio server; select a remote HTTP server",
                server.id
            );
        };
        ensure!(
            matches!(http.url, HttpUrl::Literal(_)),
            "{} is a workspace-local HTTP server; select a remote OAuth server",
            server.id
        );
        let replacement = changed_auth(&http.auth, switch)?;
        let snapshot = effective.snapshot.clone();
        let mut desired = effective.snapshot.clone();
        let source = replacement
            .map(|auth| edit_connection(&mut desired, server, auth))
            .transpose()?;
        let desired = resolve::resolve(desired)?;
        let selection = Selection {
            agents: Vec::new(),
            servers: vec![server.id.clone()],
        };
        let publication = publication::plan_connection_update(&desired, &selection, &environment)?;
        let changed = source.is_some() || publication.changes();
        let sign_in = super::sign_in(
            switch,
            configured.iter().filter_map(|agent| {
                let client = super::CLIENTS
                    .into_iter()
                    .find(|client| client.name() == agent.as_str())?;
                Some((client, server.alias(agent)))
            }),
        );
        let scope = snapshot.root.scope;
        let mut review = super::review_header(
            &server.id,
            scope == Scope::User,
            &snapshot.root.path,
            switch,
            &configured.join(", "),
        );
        if let Some(file) = &source {
            let _ = writeln!(
                review,
                "  Update {} and publish this server to its agents.",
                file.display()
            );
        }
        let notice = switch_notice(&http.auth, switch, scope);
        if let Some(notice) = &notice {
            let _ = writeln!(review, "  {notice}");
        }
        let authority_changes = publication.changes_hooks_or_approvals();
        if authority_changes {
            review.push_str("  Publish pending hook or approval changes for this server.\n");
        }
        if !changed {
            review.push_str("  Already configured.\n");
        }
        let report = json!({"scope":scope,"root":snapshot.root.path,"server":server.id,"owner":switch.owner(),"agents":configured,"source":source,"changed":changed,"sign_in":sign_in,"notice":notice,"hooks_or_approvals_changed":authority_changes});
        Ok(Self {
            snapshot,
            publication,
            source,
            changed,
            report,
            review,
            environment,
        })
    }

    pub(super) fn run(mut self, args: &AuthSetup, terminal: bool) -> Result<()> {
        let changed = self.changed;
        if changed && !args.dry_run {
            ensure!(
                !args.yes || !self.publication.changes_hooks_or_approvals(),
                "Hook and tool permission changes need review. Run `hub mcp auth setup` without --yes in a terminal."
            );
            super::confirm(args, terminal, &self.review)?;
            if let Some(source) = &self.source {
                self.publication
                    .apply_source_edit(&self.environment, &self.snapshot, source)?;
            } else {
                self.publication.apply(&self.environment)?;
            }
        } else if !args.selection.json {
            print!("{}", self.review);
        }
        let applied = changed && !args.dry_run;
        self.report["applied"] = json!(applied);
        if args.selection.json {
            println!(
                "{}",
                crate::integrations::mcp_options::json_result(self.report)
            );
        } else if applied {
            println!("Updated the login owner. Reload the affected agents.");
            super::print_sign_in(&self.report["sign_in"]);
        }
        Ok(())
    }
}

fn switch_notice(auth: &Auth, switch: Switch, scope: Scope) -> Option<String> {
    match (auth, switch) {
        (Auth::NativeOAuth { .. }, Switch::ToHub) => Some(format!(
            "Register Hub's callback http://127.0.0.1:{}/callback with the OAuth app before signing in.",
            super::DEFAULT_PORT
        )),
        (Auth::HubOAuth { credential, .. }, Switch::ToNative)
            if credential.id.is_some()
                || (scope == Scope::Project
                    && credential.scope == agent_config::model::CredentialScope::User) =>
        {
            Some("Switching to native removes the explicit Hub credential reference from this definition. The stored login stays in Hub.".to_owned())
        }
        _ => None,
    }
}

fn edit_connection(snapshot: &mut Snapshot, server: &Server, auth: Value) -> Result<PathBuf> {
    let definitions = if server.connection_from.is_local() {
        &mut snapshot.local_definitions
    } else {
        &mut snapshot.definitions
    };
    let file = definitions
        .get_mut(&server.id)
        .context("The reviewed source is missing")?;
    let mut yaml = agent_config::yaml::value(&file.bytes, &file.name())?;
    let connection = yaml["connection"]
        .as_object_mut()
        .context("The reviewed source has no HTTP connection")?;
    if auth.is_null() {
        connection.remove("auth");
    } else {
        connection.insert("auth".into(), auth);
    }
    file.bytes = serde_saphyr::to_string(&yaml)?.into_bytes();
    Ok(file.path.clone())
}

/// Preserve public client metadata. Native OAuth with discovery has no auth
/// block; a preregistered client must keep its callback pair.
fn changed_auth(auth: &Auth, switch: Switch) -> Result<Option<Value>> {
    match (auth, switch) {
        (Auth::HubOAuth { .. }, Switch::ToHub)
        | (Auth::None | Auth::NativeOAuth { .. }, Switch::ToNative) => Ok(None),
        (Auth::HubSecret { .. }, _) => {
            bail!("This definition uses an API key; choose an OAuth server")
        }
        (Auth::None, Switch::ToHub) => Ok(Some(json!({"owner":"hub","method":"oauth"}))),
        (
            Auth::NativeOAuth {
                client_id,
                callback,
                scopes,
            },
            Switch::ToHub,
        ) => Ok(Some(oauth("hub", client_id, callback, scopes.as_deref()))),
        (
            Auth::HubOAuth {
                client_id: None,
                callback: None,
                scopes: None,
                ..
            },
            Switch::ToNative,
        ) => Ok(Some(Value::Null)),
        (
            Auth::HubOAuth {
                client_id: Some(client),
                callback: Some(callback),
                scopes,
                ..
            },
            Switch::ToNative,
        ) => Ok(Some(oauth("native", client, callback, scopes.as_deref()))),
        (Auth::HubOAuth { .. }, Switch::ToNative) => bail!(
            "Native OAuth needs either discovery defaults or a public client ID and callback pair; complete the definition's public OAuth settings first"
        ),
    }
}

fn oauth(
    owner: &str,
    client: &str,
    callback: &agent_config::model::Callback,
    scopes: Option<&[String]>,
) -> Value {
    let mut auth = json!({"owner":owner,"method":"oauth","client_id":client,"callback_url":callback.callback_url,"callback_port":callback.callback_port});
    if let Some(scopes) = scopes {
        auth["scopes"] = json!(scopes);
    }
    auth
}
