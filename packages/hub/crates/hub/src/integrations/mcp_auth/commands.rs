//! `hub mcp auth headers|logout|list|show` and `hub mcp auth manager status|stop|drain`.

use super::{
    client,
    entry::{self, Location},
    home::{Home, Overrides},
    protocol::{Call, View},
    record::{self, Records, State},
    sessions,
    settings::Settings,
};
use crate::integrations::mcp_options::{AuthServer, ManagerOptions, Scope};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

struct Environment {
    home: Home,
    overrides: Overrides,
}

fn environment() -> Result<Environment> {
    let overrides = Overrides::from_environment();
    Ok(Environment {
        home: Home::locate(&overrides)?,
        overrides,
    })
}

fn print_json(value: Value) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string(&crate::integrations::mcp_options::json_result(value))?
    );
    Ok(())
}

/// The headers helper agents run before connecting: make sure the manager runs
/// and its passthrough holds the configured port, then print an empty header
/// object. Shared mode reuses a same-user login at the passthrough; native
/// mode requires the agent's own local OAuth grant. Standard output carries
/// nothing else.
///
/// Any account can listen on a loopback port, so an answering port proves
/// nothing. Only the manager, asked over its private socket, says whether it
/// holds the port; it binds the listener before it answers.
pub(crate) fn headers() -> Result<()> {
    ensure_headers_listener(None, false)?;
    println!("{{}}");
    Ok(())
}

/// Start the manager when needed and confirm its passthrough holds the
/// configured port, which it returns.
pub(crate) fn ensure_headers_listener(expected: Option<u16>, catalog: bool) -> Result<u16> {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let env = environment()?;
    let settings = env.home.settings();
    let port = Settings::load(&settings)?.port();
    if let Some(expected) = expected.filter(|expected| *expected != port) {
        bail!(
            "Workspace MCP entries target port {expected} but mcp_auth.port is {port}. Rerun hub setup and reconnect the agent, or restore port {expected} in {}",
            settings.display()
        );
    }
    loop {
        anyhow::ensure!(
            std::time::Instant::now() < until,
            "Auth headers deadline expired"
        );
        if super::transport::committed_port(&env.home, until, expected.is_some(), catalog)?
            == Some(port)
        {
            return Ok(port);
        }
        let (root, identity) = client::ensure(&env.home, &env.overrides, until)?;
        let remaining = until.saturating_duration_since(std::time::Instant::now());
        anyhow::ensure!(
            remaining >= Duration::from_millis(4),
            "Auth headers deadline expired"
        );
        let inspected = canonic_supervisor_kit::client::control(
            &root,
            &canonic_supervisor_kit::protocol::Control {
                control_version: 1,
                request_id: super::sessions::grants_token()
                    .map_err(|_| anyhow::anyhow!("No headers inspection identity"))?
                    .to_string(),
                requires: vec![],
                manager_id: Some(identity.manager_id.clone()),
                action: "status".into(),
                arguments: Value::Null,
            },
            &canonic_supervisor_kit::client::Options {
                io: Duration::from_secs(1).min(remaining / 4),
                ..canonic_supervisor_kit::client::Options::default()
            },
        );
        let reply = match inspected {
            Ok(reply)
                if reply.code == Some(canonic_supervisor_kit::protocol::Code::StaleManager)
                    || reply.manager_id != identity.manager_id =>
            {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Ok(reply) => reply,
            Err(
                canonic_supervisor_kit::Error::Absent
                | canonic_supervisor_kit::Error::Starting
                | canonic_supervisor_kit::Error::Draining
                | canonic_supervisor_kit::Error::OutcomeUnknown(_),
            ) => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        anyhow::ensure!(
            reply.code.is_none(),
            "Auth manager refused headers inspection"
        );
        if reply.data["blockers"]["passthrough"].as_u64() != Some(u64::from(port)) {
            bail!(
                "Hub's MCP passthrough cannot listen on 127.0.0.1:{port} because another program holds the port. Free that port or choose an available mcp_auth.port, then run `hub mcp auth manager stop`. After changing the port, rerun `hub setup` for workspace HTTP MCP entries. See {}",
                env.home.log().display()
            );
        }
        if expected.is_some() {
            require_workspace_support(&reply.data["blockers"], catalog)?;
        }
        client::trigger_update(&root, &identity, until);
        anyhow::ensure!(
            std::time::Instant::now() < until,
            "Auth headers deadline expired"
        );
        return Ok(port);
    }
}

pub(super) fn require_workspace_support(status: &Value, catalog: bool) -> Result<()> {
    anyhow::ensure!(
        status["workspace_mcp"] == true,
        "The running Hub passthrough predates workspace MCP. Run `hub mcp auth manager drain`, then reconnect after the manager stops"
    );
    anyhow::ensure!(
        !catalog || status["workspace_mcp_catalog"] == true,
        "The running Hub passthrough predates workspace MCP catalogs. Run `hub mcp auth manager drain`, then reconnect after the manager stops"
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn workspace_headers_check_capabilities_and_recommend_draining_outdated_managers() {
    let error = require_workspace_support(&json!({}), false).unwrap_err();
    assert!(error.to_string().contains("predates workspace MCP."));
    assert!(error.to_string().contains("`hub mcp auth manager drain`"));

    let legacy = serde_json::json!({"workspace_mcp":true});
    assert!(require_workspace_support(&legacy, false).is_ok());
    let error = require_workspace_support(&legacy, true).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("predates workspace MCP catalogs.")
    );
    assert!(error.to_string().contains("`hub mcp auth manager drain`"));
    let current = serde_json::json!({"workspace_mcp":true,"workspace_mcp_catalog":true});
    assert!(require_workspace_support(&current, true).is_ok());
}

/// How a person restores the shared remote login using a native agent.
pub(crate) fn login_hint(server: &str) -> String {
    format!("log in through an agent: `codex mcp login {server}` in Codex, `/mcp` in Claude Code")
}

pub(crate) fn logout(args: &AuthServer) -> Result<()> {
    let env = environment()?;
    let located = entry::locate(&args.selection, &args.server)?;
    let key = located.target.key()?;
    let data = client::call(&env.home, &env.overrides, &Call::Logout { key }, true)?
        .context("Hub's manager did not answer")?;
    let existed = data["logged_out"].as_bool().unwrap_or(false);
    if args.selection.json {
        return print_json(json!({ "server": args.server, "logged_out": existed}));
    }
    if existed {
        println!(
            "Logged out of {}. Its agent entries stay; to use it again, {}.",
            args.server,
            login_hint(&args.server)
        );
    } else {
        println!("{} has no Hub-held login.", args.server);
    }
    Ok(())
}

pub(super) fn selected(
    key: &super::key::SessionKey,
    projects: Option<&[String]>,
    user_only: bool,
) -> bool {
    (!user_only || key.project_id.is_none())
        && projects.is_none_or(|projects| {
            key.project_id
                .as_ref()
                .is_some_and(|id| projects.contains(id))
        })
}

pub(crate) fn list(arguments: &crate::integrations::mcp_options::AuthList) -> Result<()> {
    use crate::features::pagination;
    let selection = &arguments.selection;
    let env = environment()?;
    let mut projects = None;
    let mut user_only = false;
    if selection.project.is_some() || selection.scope.is_some() {
        let location = Location::resolve(selection)?;
        match location.scope {
            Scope::User => user_only = true,
            Scope::Project => {
                let ids = crate::integrations::mcp_config::bridge::project_ids(&location.dir)?;
                projects = Some(ids.into_iter().collect::<Vec<_>>());
            }
        }
    }
    // Validate locally too, so the CLI preserves pagination error codes even
    // when the manager's transport reports a refused call as a string.
    let records = Records::new(env.home.clone());
    let scope = pagination::scope(
        "mcp_auth_list",
        &(records.directory(), projects.as_deref(), user_only),
    )?;
    let start = pagination::start(&scope, &arguments.page)?;
    let call = Call::List {
        page: arguments.page.clone(),
        projects: projects.clone(),
        user_only,
    };
    let (running, mut result) =
        if let Some(data) = client::call(&env.home, &env.overrides, &call, false)? {
            (true, data)
        } else {
            let settings = Settings::load(&env.home.settings())?;
            let rows = records
                .ids()?
                .into_iter()
                .filter(|id| {
                    start
                        .as_ref()
                        .is_none_or(|start| id.as_bytes() > start.as_slice())
                })
                .filter_map(|id| match records.inspect(&id) {
                    Ok(Some(record))
                        if record.id() == id
                            && selected(&record.key, projects.as_deref(), user_only) =>
                    {
                        Some((id.into_bytes(), record))
                    }
                    Ok(_) => None,
                    Err(error) => {
                        eprintln!("hub: {error:#}");
                        None
                    }
                });
            (
                false,
                pagination::collect(
                    &scope,
                    &arguments.page,
                    rows,
                    |record| {
                        Ok(serde_json::to_value(sessions::view_of(
                            &record, &settings, 0,
                        ))?)
                    },
                    "hub mcp auth show",
                )?,
            )
        };
    result["manager_running"] = json!(running);
    print_list(result, running, selection.json)
}

fn print_list(result: Value, running: bool, json: bool) -> Result<()> {
    use crate::features::pagination;
    if json {
        return print_json(result);
    }
    let views: Vec<View> = serde_json::from_value(result["items"].clone())?;
    if !running {
        println!("Hub's manager is not running; showing stored records.");
    }
    if views.is_empty() {
        println!("No Hub-held MCP logins.");
    }
    let now = record::now();
    for view in &views {
        println!(
            "{}  {}  {}  {}  {}",
            view.key.resource,
            view.key.project_id.as_deref().unwrap_or("user scope"),
            view.account.as_deref().unwrap_or("-"),
            state(view),
            view.next_refresh.map_or_else(
                || "no refresh scheduled".to_owned(),
                |at| format!("refresh {}", when(at, now))
            ),
        );
    }
    if let Some(cursor) = result["next_cursor"].as_str() {
        println!(
            "Next: {}",
            pagination::next_command(std::env::args().skip(1), cursor)
        );
    }
    Ok(())
}

pub(crate) fn show(args: &AuthServer) -> Result<()> {
    let env = environment()?;
    let located = entry::locate(&args.selection, &args.server)?;
    let key = located.target.key()?;
    let reply = client::call(
        &env.home,
        &env.overrides,
        &Call::Show { key: key.clone() },
        false,
    )?;
    let (running, view, store_failure) = if let Some(data) = reply {
        let view = serde_json::from_value::<Option<View>>(data["session"].clone())
            .context("Invalid manager reply")?;
        (
            true,
            view,
            data["store_failure"].as_str().map(str::to_owned),
        )
    } else {
        let settings = Settings::load(&env.home.settings())?;
        let record = Records::new(env.home.clone()).inspect(&key.id())?;
        let view = record.map(|record| sessions::view_of(&record, &settings, 0));
        (false, view, None)
    };
    if args.selection.json {
        return print_json(json!({
            "server": args.server,
            "manager_running": running,
            "session": view,
            "store_failure": store_failure,
        }));
    }
    let Some(view) = view else {
        println!(
            "{} has no Hub-held login; {}.",
            args.server,
            login_hint(&args.server)
        );
        return Ok(());
    };
    let now = record::now();
    let time = |at: Option<u64>| at.map_or_else(|| "-".to_owned(), |at| when(at, now));
    println!("Server:        {} ({})", args.server, view.key.resource);
    println!(
        "Client:        {}",
        view.client_id.as_deref().unwrap_or("-")
    );
    println!(
        "Project:       {}",
        view.key.project_id.as_deref().unwrap_or("user scope")
    );
    println!("Account:       {}", view.account.as_deref().unwrap_or("-"));
    println!("State:         {}", state(&view));
    if let Some(failure) = store_failure {
        println!("Store error:   {failure}");
        println!(
            "Recovery:      unlock the credential store if it is locked; Hub keeps retrying. If the error stays, run `hub mcp auth logout {}`, then {}.",
            args.server,
            login_hint(&args.server)
        );
    }
    println!(
        "Scopes:        {}",
        if view.scopes.is_empty() {
            "-".to_owned()
        } else {
            view.scopes.join(" ")
        }
    );
    println!("Token expires: {}", time(view.expires_at));
    println!("Last used:     {}", when(view.last_used, now));
    println!(
        "Last refresh:  {}{}",
        time(view.last_refresh),
        view.last_outcome.map_or_default(|outcome| format!(
            " ({})",
            serde_json::to_value(outcome)
                .map_or_default(|value| value.as_str().unwrap_or_default().replace('_', " "))
        ))
    );
    println!("Next refresh:  {}", time(view.next_refresh));
    println!("Logged out:    {} if unused", when(view.logout_at, now));
    println!("Agent logins:  {}", view.grants);
    if !running {
        println!("Hub's manager is not running.");
    }
    Ok(())
}

fn state(view: &View) -> &'static str {
    match view.state {
        State::Ready => "ready",
        State::NeedsLogin => "needs login",
        State::WaitingForStore => "waiting for the credential store",
    }
}

/// A short relative time such as "in 3h" or "2d ago".
fn when(at: u64, now: u64) -> String {
    let (distance, future) = if at >= now {
        (at - now, true)
    } else {
        (now - at, false)
    };
    let text = match distance {
        0..60 => {
            return if future {
                "now".into()
            } else {
                "just now".into()
            };
        }
        60..3_600 => format!("{}m", distance / 60),
        3_600..86_400 => format!("{}h", distance / 3_600),
        _ => format!("{}d", distance / 86_400),
    };
    if future {
        format!("in {text}")
    } else {
        format!("{text} ago")
    }
}

pub(crate) fn status(options: &ManagerOptions) -> Result<()> {
    let env = environment()?;
    let Some((root, identity)) = client::inspect(&env.home)? else {
        if options.json {
            return print_json(json!({"running": false}));
        }
        println!("Hub's manager is not running.");
        return Ok(());
    };
    let reply = client::control(&root, &identity, "status")?;
    let data = &reply.data;
    let handover = if data["blockers"]["handover"]["fingerprint"]
        .as_str()
        .is_some_and(|fingerprint| fingerprint != super::transport::fingerprint())
    {
        json!({"phase":"deferred","reason":"Resident HTTP/TLS code changed; stop or drain the auth manager to replace it"})
    } else {
        data["blockers"]["handover"]["latest"].clone()
    };
    if options.json {
        return print_json(json!({
            "running": true,
            "version": identity.build,
            "lifecycle": data["lifetime"]["state"],
            "sessions": data["blockers"]["sessions"],
            "passthrough_port": data["blockers"]["passthrough"],
            "pid": data["blockers"]["pid"],
            "handover":handover,
        }));
    }
    let listening = data["blockers"]["passthrough"].as_u64().map_or_else(
        || "the passthrough is not listening".to_owned(),
        |port| format!("passthrough on 127.0.0.1:{port}"),
    );
    println!(
        "Hub's manager {} is running: {} sessions stored, {listening}.",
        identity.build,
        data["blockers"]["sessions"].as_u64().unwrap_or(0),
    );
    if let Some(phase) = handover["phase"].as_str() {
        println!(
            "Auth update: {phase}{}",
            handover["reason"]
                .as_str()
                .map_or(String::new(), |reason| format!(" — {reason}"))
        );
    }
    Ok(())
}

fn stopped(options: &ManagerOptions) -> Result<()> {
    if options.json {
        return print_json(json!({"running": false}));
    }
    println!("Hub's manager is stopped.");
    Ok(())
}

pub(crate) fn stop(options: &ManagerOptions) -> Result<()> {
    let env = environment()?;
    let Some((root, identity)) = client::inspect(&env.home)? else {
        return stopped(options);
    };
    let action = if identity
        .capabilities
        .iter()
        .any(|capability| capability == "hub-auth-stored-retirement-v1")
    {
        "auth_retire_if_empty"
    } else {
        "retire_if_empty"
    };
    let reply = client::control(&root, &identity, action)?;
    if reply.data["retired"].as_bool() != Some(true) {
        bail!(
            "Hub's manager is in use (a request, login or token refresh is under way); `hub mcp auth manager drain` stops it after requests in flight finish"
        );
    }
    if !client::wait_absent(&root, Duration::from_secs(10)) {
        bail!("Hub's manager accepted the stop but has not exited yet");
    }
    stopped(options)
}

pub(crate) fn drain(options: &ManagerOptions) -> Result<()> {
    let env = environment()?;
    let Some((root, identity)) = client::inspect(&env.home)? else {
        return stopped(options);
    };
    client::control(&root, &identity, "drain")?;
    if client::wait_absent(&root, Duration::from_mins(1)) {
        return stopped(options);
    }
    if options.json {
        return print_json(json!({"running": true, "draining": true}));
    }
    println!("Hub's manager refuses new connections and stops once requests in flight finish.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times_read_naturally() {
        assert_eq!(when(1_000, 1_000), "now");
        assert_eq!(when(1_000 + 7_200, 1_000), "in 2h");
        assert_eq!(when(1_000, 1_000 + 3 * 86_400), "3d ago");
        assert_eq!(when(1_000, 1_030), "just now");
    }
}
