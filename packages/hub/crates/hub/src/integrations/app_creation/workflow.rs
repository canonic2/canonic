//! Coordinates app review, provider mutations, publication and native handoffs.

use super::{
    Plan, Provider, Request, Token,
    preparation::{self, APP_SETTINGS, Prepared, Target, URL},
    slack::{self, Slack},
    state::{Checkpoint, Phase},
};
use crate::integrations::agent_config::publication::Held;
use crate::integrations::agent_config::remote;
use crate::integrations::mcp_config::native;
use crate::integrations::mcp_options::Cancelled;
use crate::integrations::mcp_project::Project;
use crate::interface::console::Console;
use anyhow::{Context, Result, ensure};
use std::path::Path;

pub(crate) fn run(args: &Request, claude_bin: &Path) -> Result<()> {
    Console::require_interactive()?;
    let Prepared {
        mut state,
        target,
        report,
    } = preparation::prepare(args, false, false)?;
    if target.is_some() {
        native::preflight(state.plan.clients[0], claude_bin)?;
    }
    println!("{}", preparation::human(&report));
    ensure!(
        Console::confirm(if state.app_id.is_some() {
            "Apply this reviewed app configuration?"
        } else {
            "Create this reviewed Slack app?"
        })?,
        Cancelled("Cancelled; no app or configuration changed")
    );
    println!(
        "At {APP_SETTINGS}, open Your App Configuration Tokens → Generate Token for the intended Slack workspace. Paste the access token below. Hub uses it for this run."
    );
    let mut provider = Slack::new();
    let token = validated_token(&mut provider, &state.plan)?;
    let Some(target) = target else {
        provision(&mut provider, &token, &mut state, None).map_err(|error| {
            if matches!(error.downcast_ref::<super::ProviderError>(), Some(super::ProviderError::Uncertain)) {
                error.context(format!("Find the app at {APP_SETTINGS} and rerun with --app-only --app-id APP_ID --client-id CLIENT_ID"))
            } else {
                error
            }
        })?;
        drop(token);
        return app_only(&state);
    };
    let lease = target.project.lease()?;
    check(&target, &state.plan.key)?;
    state.save(&target.project.root)?;
    provision(
        &mut provider,
        &token,
        &mut state,
        Some(&target.project.root),
    )?;
    drop(token);
    finish_publication(&target, &mut state, &lease)?;
    drop(lease);
    finish(
        &target.project,
        &mut state,
        claude_bin,
        &target.alias,
        args.no_browser,
    )
}

fn validated_token(provider: &mut dyn Provider, plan: &Plan) -> Result<Token> {
    let manifest = slack::manifest(plan);
    loop {
        let token = match Token::parse(Console::secret("App configuration token (hidden)")?) {
            Ok(token) => token,
            Err(error) => {
                println!("{error}");
                continue;
            }
        };
        match provider.validate(&token, &manifest) {
            Ok(()) => return Ok(token),
            Err(error) if error.invalid_token() => {
                println!("Slack rejected the configuration token. Enter a new access token.");
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn check(target: &Target, key: &str) -> Result<()> {
    ensure!(
        Checkpoint::load(&target.project.root, key)? == target.saved,
        "The app checkpoint changed after review; rerun the command to review the recorded app"
    );
    target.project.revalidate()?;
    target.publication.validate_source_edit(&target.before)?;
    Ok(())
}

pub(super) fn finish_publication(
    target: &Target,
    state: &mut Checkpoint,
    lease: &crate::integrations::mcp_project::Lease,
) -> Result<()> {
    let client_id = state.client_id.as_deref().context("App was created but its client ID is unavailable; resume with --client-id from Slack app settings")?;
    let project = &target.project;
    let entries = crate::integrations::mcp_project::lock_entries(&project.root)?;
    target.publication.validate_source_edit(&target.before)?;
    let agents = ["claude".into()];
    target.source.write(
        &project.root,
        URL,
        client_id,
        &preparation::callback(&state.plan),
        &agents,
    )?;
    remote::publish(
        &project.sources,
        &state.plan.key,
        &agents,
        Held {
            entries: &entries,
            lease,
        },
        &target.environment,
    )?;
    if state.phase != Phase::Authorized {
        state.phase = Phase::Configured;
    }
    state.save(&project.root)
}

/// Print the configuration of an app created without a project.
fn app_only(state: &Checkpoint) -> Result<()> {
    let app_id = state.app_id.as_deref().unwrap_or_default();
    let client_id = state.client_id.as_deref().with_context(|| format!("App {app_id} was created but its client ID is unavailable; rerun with --app-only --app-id {app_id} --client-id CLIENT_ID from Slack app settings"))?;
    println!("App ready: {APP_SETTINGS}/{app_id}\nApp ID: {app_id} · client ID: {client_id}");
    println!(
        "Add this server to Claude Code's project .mcp.json:\n{}",
        serde_json::to_string_pretty(&configuration(&state.plan, client_id)?)?
    );
    println!(
        "Then authorize it in the intended Slack workspace with `claude mcp login {key}`.\nFor a login that belongs to that project alone, run `hub mcp auth setup {key}` in the project first; Hub then holds the login and every agent there logs in through /mcp or `codex mcp login {key}`.",
        key = state.plan.key
    );
    Ok(())
}

/// Claude Code's `.mcp.json` document for the app, from the shared encoder.
pub(super) fn configuration(plan: &Plan, client_id: &str) -> Result<serde_json::Value> {
    let entry = crate::integrations::hosts::entry(
        "claude",
        &plan.key,
        &crate::integrations::hosts::NativeConnection::Http {
            url: URL,
            headers: &std::collections::BTreeMap::new(),
            oauth: Some(crate::integrations::hosts::NativeOAuth {
                client_id,
                callback_url: &plan.callback_url,
                callback_port: plan.callback_port,
            }),
        },
    )?;
    let mut servers = serde_json::Map::new();
    servers.insert(plan.key.clone(), entry);
    Ok(serde_json::json!({ "mcpServers": servers }))
}

fn finish(
    project: &Project,
    state: &mut Checkpoint,
    claude_bin: &Path,
    alias: &str,
    no_browser: bool,
) -> Result<()> {
    println!(
        "App configured: {APP_SETTINGS}/{}",
        state.app_id.as_deref().unwrap_or_default()
    );
    println!(
        "Reload Claude Code, then sign in to {alias} from /mcp in the intended Slack workspace."
    );
    if Console::confirm("Start native OAuth now?")? {
        native::login(claude_bin, &project.root, alias, no_browser)?;
        let _lease = project.lease()?;
        ensure!(
            Checkpoint::load(&project.root, &state.plan.key)?.as_ref() == Some(state),
            "The app checkpoint changed during sign-in; the connection can be checked in Claude /mcp"
        );
        state.phase = Phase::Authorized;
        state.save(&project.root)?;
        println!("Native OAuth completed.");
    }
    println!("Check tool availability and the Slack workspace in Claude /mcp.");
    Ok(())
}

pub(super) fn reconcile(args: &Request, state: &mut Checkpoint) -> Result<()> {
    if let Some(id) = &args.app_id {
        ensure!(
            slack::identifier(id) && id.starts_with('A'),
            "Invalid app ID"
        );
        ensure!(
            state.app_id.as_ref().is_none_or(|previous| previous == id),
            "Recovery app ID conflicts with the checkpoint"
        );
        state.app_id = Some(id.clone());
        state.phase = Phase::Created;
    }
    if let Some(id) = &args.client_id {
        ensure!(
            slack::identifier(id) && state.app_id.is_some(),
            "Client ID recovery requires an existing app ID"
        );
        ensure!(
            state
                .client_id
                .as_ref()
                .is_none_or(|previous| previous == id),
            "Recovery client ID conflicts with the checkpoint"
        );
        state.client_id = Some(id.clone());
    }
    ensure!(
        state.phase != Phase::Creating || state.app_id.is_some(),
        "Previous create result is uncertain. Find the existing app in Slack settings and resume with --app-id and --client-id; automatic creation is blocked"
    );
    Ok(())
}

/// Create the app once, then verify and repair its settings. Without `root`
/// no checkpoint is kept, as with `--app-only`.
pub(super) fn provision(
    provider: &mut dyn Provider,
    token: &Token,
    state: &mut Checkpoint,
    root: Option<&Path>,
) -> Result<()> {
    let save = |state: &Checkpoint| root.map_or(Ok(()), |root| state.save(root));
    ensure!(
        state.phase != Phase::Creating || state.app_id.is_some(),
        "Creation result is uncertain; reconcile the existing app ID before retrying"
    );
    let manifest = slack::manifest(&state.plan);
    if state.app_id.is_none() {
        state.phase = Phase::Creating;
        save(state)?;
        match provider.create(token, &manifest) {
            Ok(created) => {
                state.app_id = Some(created.app_id);
                state.client_id = created.client_id;
                state.phase = Phase::Created;
                save(state)?;
            }
            Err(
                error @ (super::ProviderError::Rejected { .. }
                | super::ProviderError::RateLimited(_)),
            ) => {
                state.phase = Phase::Validated;
                save(state)?;
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    let id = state.app_id.as_deref().context("Missing recorded app ID")?;
    let mut actual = provider.export(token, id)?;
    if !slack::verify(&state.plan, &actual) {
        let mut manifest = manifest;
        slack::keep_registered_redirects(&actual, &mut manifest);
        merge(&mut actual, &manifest);
        provider.validate(token, &actual)?;
        provider.update(token, id, &actual)?;
        actual = provider.export(token, id)?;
        ensure!(
            slack::verify(&state.plan, &actual),
            "Exported app settings do not match the reviewed plan; checkpoint retained"
        );
    }
    Ok(())
}

fn merge(target: &mut serde_json::Value, source: &serde_json::Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in source {
            merge(target.entry(key).or_insert(serde_json::Value::Null), value);
        }
    } else {
        *target = source.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::agent_config::{
        model::Callback, publication::Environment, remote::RemoteSource,
    };
    use crate::integrations::app_creation::{Plan, Preset};
    use crate::integrations::mcp_config::Client;
    use assert_fs::TempDir;
    use serde_json::Value;

    fn sources(project: &Path) -> crate::integrations::agent_config::layout::Root {
        crate::integrations::agent_config::layout::Root::new(
            project.to_path_buf(),
            crate::integrations::agent_config::layout::Scope::Project,
        )
    }

    fn checkpoint() -> Checkpoint {
        let mut state = Checkpoint::new(Plan {
            name: "Acme Slack MCP".into(),
            key: "slack-acme".into(),
            preset: Preset::ReadSearch,
            clients: vec![Client::Claude],
            callback_url: "http://localhost:3118/callback".into(),
            callback_port: 3118,
        });
        state.app_id = Some("A123ACME".into());
        state.client_id = Some("123.456".into());
        state
    }

    fn configured() -> TempDir {
        let root = TempDir::new().unwrap();
        std::fs::create_dir(root.path().join(".hub")).unwrap();
        std::fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        root
    }

    fn publication_environment(root: &TempDir) -> Environment {
        let root = root.path().canonicalize().unwrap();
        Environment {
            lock_dir: root.join("locks"),
            agent_homes: std::collections::BTreeMap::new(),
            auth_settings: None,
            installed_hub: None,
        }
    }

    #[test]
    fn publication_preflight_refuses_an_unowned_entry_without_writing_the_source() {
        let root = configured();
        let environment = publication_environment(&root);
        let native = "{\"mcpServers\":{\"slack-acme\":{\"command\":\"unowned\"}}}";
        std::fs::write(root.path().join(".mcp.json"), native).unwrap();
        let state = checkpoint();
        let source = RemoteSource::read_in(&sources(root.path()), &state.plan.key).unwrap();
        let error = source
            .plan(
                root.path(),
                URL,
                "pending-client-id",
                &Callback {
                    callback_url: state.plan.callback_url,
                    callback_port: state.plan.callback_port,
                },
                &["claude".into()],
                &environment,
            )
            .err()
            .expect("an unowned native server must block publication");
        assert_eq!(error.code(), "ownership_conflict");
        assert!(error.to_string().contains("slack-acme"));
        assert!(error.to_string().contains(".mcp.json"));
        assert!(!root.path().join(&source.path).exists());
        assert!(!root.path().join(".hub/local").exists());
        assert_eq!(
            std::fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
            native
        );
    }

    #[test]
    #[cfg(unix)]
    fn publication_preflight_reports_actual_aliases_and_redacts_local_values() {
        use std::os::unix::fs::PermissionsExt;
        let root = configured();
        let environment = publication_environment(&root);
        std::fs::create_dir(root.path().join(".hub/mcp")).unwrap();
        let shared = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.slack.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: old-client\n    callback_url: http://localhost:3119/old\n    callback_port: 3119\ntargets:\n  claude:\n    alias: team-slack\n";
        std::fs::write(root.path().join(".hub/mcp/slack-acme.yml"), shared).unwrap();
        std::fs::create_dir_all(root.path().join(".hub/local/mcp")).unwrap();
        let local = root.path().join(".hub/local/mcp/slack-acme.yml");
        std::fs::write(&local, "schema_version: 1\nconnection:\n  transport: http\n  url: https://private.example.com/mcp\n").unwrap();
        std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o600)).unwrap();
        let state = checkpoint();
        let source = RemoteSource::read_in(&sources(root.path()), &state.plan.key).unwrap();
        let (_, publication) = source
            .plan(
                root.path(),
                URL,
                "pending-client-id",
                &Callback {
                    callback_url: state.plan.callback_url,
                    callback_port: state.plan.callback_port,
                },
                &["claude".into()],
                &environment,
            )
            .unwrap();
        let review = publication.review();
        let entries = review["entries"].as_array().unwrap();
        assert!(entries.iter().any(|entry| {
            entry["destination"] == ".mcp.json"
                && entry["alias"] == "team-slack"
                && entry["private"] == true
        }));
        assert!(!review.to_string().contains("private.example.com"));
        assert_eq!(
            std::fs::read_to_string(root.path().join(&source.path)).unwrap(),
            shared
        );
        assert!(!root.path().join(".mcp.json").exists());
        assert!(!root.path().join(".hub/local/apps").exists());
    }

    #[test]
    fn a_hub_owned_login_for_a_provisioned_app_keeps_hub_and_registers_its_callback() {
        let root = configured();
        std::fs::create_dir(root.path().join(".hub/mcp")).unwrap();
        let shared = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.slack.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n    credential:\n      scope: user\n";
        std::fs::write(root.path().join(".hub/mcp/slack-acme.yml"), shared).unwrap();
        let state = checkpoint();
        let source = RemoteSource::read_in(&sources(root.path()), &state.plan.key).unwrap();
        source
            .write(
                root.path(),
                URL,
                "123.456",
                &Callback {
                    callback_url: state.plan.callback_url.clone(),
                    callback_port: state.plan.callback_port,
                },
                &["claude".into()],
            )
            .unwrap();
        let written: serde_json::Value = serde_saphyr::from_str(
            &std::fs::read_to_string(root.path().join(".hub/mcp/slack-acme.yml")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["connection"]["auth"]["owner"], "hub");
        assert_eq!(written["connection"]["auth"]["client_id"], "123.456");
        // Hub logs in with the app through its own passthrough callback.
        assert!(
            super::super::slack::redirect_urls(&state.plan)
                .contains(&"http://127.0.0.1:4850/callback".to_owned())
        );
    }

    #[test]
    fn rewriting_an_app_source_keeps_its_native_login_and_other_settings() {
        let root = configured();
        std::fs::create_dir(root.path().join(".hub/mcp")).unwrap();
        std::fs::write(
            root.path().join(".hub/mcp/slack-acme.yml"),
            "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.slack.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    scopes: [search:read, chat:write]\n    client_id: old-client\n    callback_url: http://localhost:3119/old\n    callback_port: 3119\npermissions:\n  tools:\n    search: allow\n",
        )
        .unwrap();
        let state = checkpoint();
        let source = RemoteSource::read_in(&sources(root.path()), &state.plan.key).unwrap();
        source
            .write(
                root.path(),
                URL,
                "123.456",
                &Callback {
                    callback_url: state.plan.callback_url.clone(),
                    callback_port: state.plan.callback_port,
                },
                &["claude".into()],
            )
            .unwrap();
        let written: Value = serde_saphyr::from_slice(
            &std::fs::read(root.path().join(".hub/mcp/slack-acme.yml")).unwrap(),
        )
        .unwrap();
        assert_eq!(written["connection"]["auth"]["owner"], "native");
        assert_eq!(written["connection"]["auth"]["client_id"], "123.456");
        assert_eq!(
            written["connection"]["auth"]["scopes"],
            serde_json::json!(["search:read", "chat:write"])
        );
        assert_eq!(
            written["connection"]["auth"]["callback_url"],
            state.plan.callback_url
        );
        assert_eq!(
            written["connection"]["auth"]["callback_port"],
            state.plan.callback_port
        );
        assert_eq!(written["permissions"]["tools"]["search"], "allow");
        // A changed source after review refuses the write.
        assert!(source.revalidate(root.path()).is_err());
    }
}
