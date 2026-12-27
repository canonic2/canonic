//! A typed tool with an injected service and no handwritten JSON Schema.
use canonic_mcp_kit::{
    Annotations, ModernOptions, ServerInfo,
    router::{Services, ToolRouter},
    stdio::{self, Options},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{error::Error, io, sync::Arc};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Lookup {
    service: String,
}

#[derive(Serialize, JsonSchema)]
struct Status {
    running: bool,
}

struct Monitor(&'static [&'static str]);

fn main() -> Result<(), Box<dyn Error>> {
    let mut services = Services::default();
    services.register(Monitor(&["acme-api", "acme-mail"]))?;
    let status = services
        .typed(
            "status",
            "Check whether an Acme service is running.",
            |lookup: Lookup, context, monitor: &Monitor| {
                context.check().map_err(|_| "Request cancelled")?;
                Ok(Status {
                    running: monitor.0.contains(&lookup.service.as_str()),
                })
            },
        )?
        .with_annotations(Annotations {
            read_only_hint: Some(true),
            ..Annotations::default()
        });
    let info = ServerInfo::new("acme", "1");
    let router = Arc::new(ToolRouter::new(info.clone(), [status])?);
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(info));
    #[expect(
        clippy::bufreader_stdin,
        reason = "stdio::serve moves the reader to another thread and StdinLock is not Send"
    )]
    let input = io::BufReader::new(io::stdin());
    stdio::serve(
        Arc::clone(&router),
        router.catalog(),
        input,
        io::stdout().lock(),
        &options,
    )?;
    Ok(())
}
