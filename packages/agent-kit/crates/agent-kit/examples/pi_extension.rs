//! Apply service tiers through a trusted local Pi SDK with no model calls.
use canonic_agent_kit::{
    pi::{
        line,
        models::{Key, Model},
        tiers::{Extension, Preset, Tier},
    },
    sessions::{Exchange, InputMode, Limits, NativeProcess},
};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).map(PathBuf::from);
    let node = args.next().ok_or("supply an absolute Node path")?;
    let sdk = args.next().ok_or("supply an absolute Pi SDK path")?;
    if !node.is_absolute() || !sdk.is_absolute() || args.next().is_some() {
        return Err("expected only absolute Node and SDK paths".into());
    }
    let temp = tempfile::Builder::new().prefix("pi-extension-").tempdir()?;
    let home = temp.path().canonicalize()?;
    let hook = Extension::new(&home)?;
    let mut command = Command::new(node);
    command
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("PI_CODING_AGENT_DIR", home.join("profile"))
        .env("PI_OFFLINE", "1")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/pi_extension/runner.mjs"))
        .arg(sdk)
        .arg(hook.path());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(verify(&hook, command))
}

fn model(api: &str, tier: &str) -> Model {
    Model {
        key: Key {
            provider: "example".into(),
            id: "local".into(),
        },
        name: "Local".into(),
        api: api.into(),
        input: vec!["text".into()],
        reasoning: false,
        context_window: 4096,
        max_tokens: 1024,
        service_tiers: Some(vec![Tier {
            id: tier.into(),
            label: tier.into(),
            description: None,
        }]),
    }
}

async fn apply(pipe: &mut Exchange, api: &str, target: &str, patch: &Value) -> Result<()> {
    let payload = json!({"model":target,"messages":[],"metadata":{"sequence":42}});
    let request = json!({"type":"request","model":{"id":"local","provider":"example","api":api},"payload":payload});
    pipe.send(&line(&request)?).await?;
    let mut expected = payload;
    if let Some(fields) = patch.as_object() {
        for (field, value) in fields {
            expected[field].clone_from(value);
        }
    }
    let result = pipe.next_record().await?;
    if result["payload"] != expected {
        return Err("unexpected payload from Pi extension runner".into());
    }
    Ok(())
}

async fn verify(hook: &Extension, command: Command) -> Result<()> {
    let limits = Limits {
        timeout: Some(Duration::from_secs(30)),
        ..Limits::default()
    };
    let process = NativeProcess::spawn(command.into())?;
    let mut pipe = process.exchange(Vec::new(), InputMode::Interactive, limits)?;
    let ready = pipe.next_record().await?;
    if ready["ready"] != true {
        return Err(match ready["failed"].as_str() {
            Some("import") => "cannot import Pi SDK",
            Some("load") => "Pi SDK could not load the generated extension",
            _ => "Pi SDK could not bind the request handler",
        }
        .into());
    }
    println!("Pi loaded the extension and registered its request hook");
    for (api, tier, patch) in [
        (
            "openai-responses",
            "priority",
            json!({"service_tier":"priority"}),
        ),
        ("anthropic-messages", "fast", json!({"speed":"fast"})),
    ] {
        let selected = model(api, tier)
            .tier(Preset::Advertised, tier)?
            .ok_or("missing tier")?;
        hook.set(Some(&selected))?;
        apply(&mut pipe, api, "local", &patch).await?;
        apply(&mut pipe, api, "other", &Value::Null).await?;
        hook.set(None)?;
        apply(&mut pipe, api, "local", &Value::Null).await?;
        println!("Verified {api} selection, route guard and reset");
    }
    drop(pipe.finish().await?);
    Ok(())
}
