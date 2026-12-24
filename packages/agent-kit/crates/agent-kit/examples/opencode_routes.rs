//! Check trusted local `OpenAPI` or configuration schemas offline.
use canonic_agent_kit::{opencode::api::Api, storage};
use serde_json::{Value, json};
use std::{error::Error, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(feature = "relay")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--config")
    {
        return configuration();
    }
    let path = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("supply an absolute local OpenAPI path")?,
    );
    if !path.is_absolute() {
        return Err("expected an absolute path".into());
    }
    let source = storage::read(&path)?.ok_or("missing schema")?;
    let schema: Value = serde_json::from_str(&source)?;
    let api = Api::discover(&schema)?;
    let mut total = 0;
    for (id, op) in api.operations() {
        let ids: Vec<_> = op
            .template
            .split('/')
            .filter_map(|part| {
                if part == "*" {
                    Some(("*", "acme/note 1.md"))
                } else {
                    Some((part.strip_prefix('{')?.strip_suffix('}')?, "acme"))
                }
            })
            .collect();
        let mut query = Vec::new();
        for item in op.definition["parameters"].as_array().into_iter().flatten() {
            if item["in"] == "query" && item["required"] == true {
                query.push((
                    item["name"]
                        .as_str()
                        .ok_or("missing parameter name")?
                        .to_owned(),
                    "acme".to_owned(),
                ));
            }
        }
        let input = &op.definition["requestBody"];
        let request = if input["content"]["application/octet-stream"].is_object() {
            api.upload(id, &ids, query, &[])?.request
        } else {
            let body = (input["required"] == true).then(|| json!({}));
            api.prepare(id, &ids, query, body)?
        };
        let route = api.route(request.method, &request.path)?;
        if route.operation != id
            || ids
                .iter()
                .any(|(key, value)| route.ids.get(key).map(String::as_str) != Some(*value))
        {
            return Err("route mismatch".into());
        }
        total += 1;
    }
    println!("{total} operations round-tripped");
    if let Some(option) = std::env::args_os().nth(2) {
        if option != "--contracts" || std::env::args_os().nth(3).is_some() {
            return Err("expected a single --contracts option after the path".into());
        }
        #[cfg(feature = "relay")]
        contracts(&api)?;
        #[cfg(not(feature = "relay"))]
        return Err("enable the relay feature for --contracts".into());
    }
    Ok(())
}

#[cfg(feature = "relay")]
fn published_servers() -> Result<Value, Box<dyn Error>> {
    use canonic_agent_kit::{
        Format,
        entries::{Connection, EnvValue, OAuth},
        opencode::mcp::{
            Mode,
            publication::{Edit, Entry, Options, edit},
        },
    };
    use std::collections::BTreeMap;
    let local = Entry::encode(
        &Connection::Stdio {
            command: "acme",
            args: &["serve".into()],
            cwd: Some("tools"),
            env: &BTreeMap::from([("KEY".into(), EnvValue::Reference("ACME_KEY".into()))]),
        },
        Options {
            pool: Some(true),
            disabled: Some(true),
            ..Options::default()
        },
    )?;
    let remote = Entry::encode(
        &Connection::Http {
            url: "https://example.com/mcp",
            headers: &BTreeMap::new(),
            oauth: Some(OAuth {
                client_id: "example",
                callback_url: "http://127.0.0.1:4311/callback",
                callback_port: 4311,
            }),
        },
        Options {
            protocol: Some(Mode::Discover),
            codemode: Some(false),
            execution_ms: Some(1500),
            ..Options::default()
        },
    )?;
    let text = edit("{}", Format::Json, "files", Edit::Create(&local))?;
    let text = edit(&text, Format::Json, "docs", Edit::Create(&remote))?;
    Ok(serde_json::from_str(&text)?)
}

#[cfg(feature = "relay")]
fn configuration() -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::{
        config::{Layer, schema::Schema},
        policy::Source,
    };
    let paths = std::env::args_os()
        .skip(2)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let [config, models] = paths.as_slice() else {
        return Err("expected configuration and model schema paths".into());
    };
    if !config.is_absolute() || !models.is_absolute() {
        return Err("expected absolute paths".into());
    }
    let text = storage::read(models)?.ok_or("missing model schema")?;
    let schema = Schema::parse(
        &storage::read(config)?.ok_or("missing config schema")?,
        &text,
    )?;
    let list: Value = serde_json::from_str(&text)?;
    let first = list
        .pointer("/$defs/Model/enum/0")
        .and_then(Value::as_str)
        .ok_or("missing model")?;
    for doc in [
        json!({"model":"acme/hosted#fast","share":"manual","formatter":true,"lsp":false,
            "permissions":[{"action":"read","resource":"*","effect":"ask"}]}),
        json!({"model":{"providerID":"example","model":"group/model","variant":"fast"},
            "providers":{"example":{"discovery":{"format":"openai","path":"/v1/models"}}}}),
        json!({"small_model":first,"agent":{"review":{"model":first}},
            "command":{"check":{"template":"review","model":first}}}),
        published_servers()?,
    ] {
        schema.validate(&Layer::parse(Source::Global, &doc.to_string())?)?;
    }
    for doc in [
        json!({"unexpected":true}),
        json!({"share":"typo"}),
        json!({"model":"missing-provider"}),
        json!({"small_model":"example/not-in-catalog"}),
        json!({"agent":{"review":{"model":"example/not-in-catalog"}}}),
        json!({"command":{"check":{"template":"review","model":"example/not-in-catalog"}}}),
        json!({"providers":{"example":{"discovery":{"format":"openai","path":"//other"}}}}),
        json!({"permissions":[{"action":"read","resource":"*","effect":"typo"}]}),
        json!({"mcp":{"servers":{"files":{"type":"local","command":["acme"],"enabled":true}}}}),
        json!({"mcp":{"servers":{"docs":{"type":"remote","url":"https://example.com",
            "oauth":{"callback_url":"http://127.0.0.1:4311/callback"}}}}}),
    ] {
        if schema
            .validate(&Layer::parse(Source::Global, &doc.to_string())?)
            .is_ok()
        {
            return Err("unexpected configuration accepted".into());
        }
    }
    println!("4 valid and 10 invalid configuration documents checked");
    Ok(())
}

#[cfg(feature = "relay")]
fn contracts(api: &Api<'_>) -> Result<(), Box<dyn Error>> {
    compile_catalog(api)?;
    let marker = api.component("V2Event.server.connected")?;
    marker.check(&json!({"id":"evt_example","type":"server.connected","data":{"stream":"s"}}))?;
    if marker
        .check(&json!({"id":"evt_example","type":"server.connected","data":{"streamID":"s"}}))
        .is_ok()
    {
        return Err("unexpected stream ID alias accepted".into());
    }
    api.component("V2Event.rpc")?.check(&json!({
        "id":"evt_example","created":1,"type":"rpc.catalog.changed",
        "location":{"directory":"/work"},"data":{"name":"first"}
    }))?;
    api.input("rpc.call")?.check(&json!({"input":false}))?;
    api.output("rpc.call", 200)?.check(&json!({"output":17}))?;
    let credential = api.input("credential.create")?;
    credential.check(&json!({"integrationID":"team","value":{"type":"key","key":"fixture"}}))?;
    if credential
        .check(&json!({"integrationID":"team","value":{"type":"key"}}))
        .is_ok()
    {
        return Err("keyless credential accepted".into());
    }
    api.output("integration.oauth.status", 200)?.check(&json!({
        "location":{"directory":"/work"},
        "data":{"status":"complete","time":{"created":0,"expires":30}}
    }))?;
    api.input("experimental.space.subscribe")?.check(&json!({
        "stream":"s","spaces":[{"space":"history","cursor":"one"}]
    }))?;
    api.output("experimental.space.sync", 200)?
        .check(&json!({"pages":[{
            "space":"history","type":"delta","epoch":"old","revision":2,
            "entries":[],"deleted":["gone"],"cursor":"two"
        }]}))?;
    println!("8 valid and 2 invalid JSON samples checked");
    session_exchange(api)?;
    inference(api)?;
    Ok(())
}

#[cfg(feature = "relay")]
fn compile_catalog(api: &Api<'_>) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::api::schema::router::Router;
    let mut router = Router::new(api);
    let mut checked = 0;
    let mut streams = 0;
    let mut failed = Vec::new();
    for (id, op) in api.operations() {
        if router.mount(id).is_err() {
            failed.push(id);
            continue;
        }
        let definition = op.definition;
        let input = &definition["requestBody"]["content"];
        let responses = &definition["responses"];
        if (!input.is_null() && !input["application/json"].is_object())
            || (responses.get("204").is_none()
                && !responses["200"]["content"]["application/json"].is_object())
        {
            streams += 1;
        } else if api.contract(id).is_ok() {
            checked += 1;
        } else {
            failed.push(id);
        }
    }
    println!(
        "{checked} JSON and empty response contracts compiled, {streams} separate media operations, {} hosted routes",
        checked + streams
    );
    if !failed.is_empty() {
        return Err(format!("uncompiled operations {failed:?}").into());
    }
    Ok(())
}

#[cfg(feature = "relay")]
fn inventory(
    api: &Api<'_>,
    session: &canonic_agent_kit::opencode::api::session::Session<'_>,
) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::api::{
        Response,
        session::{assets::Assets, browse::Search},
    };
    let ok = |body: Value| Response {
        status: 200,
        body: Some(body),
    };
    let filter = Search {
        parent: Some("null"),
        archived: Some(false),
        limit: Some(10),
        ..Search::default()
    };
    let mut search = api.sessions(filter, 1)?;
    search
        .next(|_| Ok(ok(json!({"data":[],"cursor":{}}))))?
        .ok_or("missing session page")?;
    let running =
        api.active_sessions(|_| Ok(ok(json!({"data":{"ses_example":{"type":"running"}}}))))?;
    if !running.contains(session.id()) {
        return Err("missing active session".into());
    }
    let mut gallery = session.assets(
        Assets {
            types: &["image", "video"],
            ..Assets::default()
        },
        1,
    )?;
    gallery
        .next(|_| Ok(ok(json!({"data":[],"cursor":{}}))))?
        .ok_or("missing asset page")?;
    session.context(|_|Ok(ok(json!({"data":[{"id":"msg_example","time":{"created":1},"text":"hello","type":"user"}]}))))?;
    api.machine_ticket("worker:/a", |_| {
        Ok(ok(json!({"data":{
            "url":"/api/experimental/machine/file/read?path=worker%3A%2Fa"
        }})))
    })?
    .read(0)?;
    println!("session search, activity, assets, context and file grant checked");
    Ok(())
}

#[cfg(feature = "relay")]
fn inference(api: &Api<'_>) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::api::{
        Response,
        generate::{Audio, Status, Task},
    };
    let ok = |data: &Value| Response {
        status: 200,
        body: Some(json!({"data":data})),
    };
    let model = json!({"providerID":"local","id":"fixture","variant":"v"});
    let prompt = json!({"prompt":"fixture","model":model});
    for task in [Task::Text, Task::LegacyText] {
        api.generate(task, prompt.clone(), |_| Ok(ok(&json!({"text":"done"}))))?;
    }
    let image = json!({"type":"image","mime":"image/png","data":"AQI="});
    api.generate(Task::Image, prompt.clone(), |_| {
        Ok(ok(&json!({"images":[image]})))
    })?;
    api.generate(
        Task::Transcription,
        json!({"model":model,"audio":{"mime":"audio/pcm","data":"AQI="},"timestamps":"word"}),
        |_| {
            Ok(ok(
                &json!({"text":"test","words":[{"text":"test","startSeconds":0,"endSeconds":1}]}),
            ))
        },
    )?;
    api.generate(
        Task::Decisions,
        json!({
            "model":model,"input":[{"type":"text","text":"fixture"}],
            "questions":[{"type":"predicate","name":"matches","instructions":"test"}]
        }),
        |_| {
            Ok(ok(
                &json!({"answers":[{"type":"predicate","name":"matches","probability":0.5}]}),
            ))
        },
    )?;
    api.speech(json!({"model":model,"text":"test"}), 8, |_| {
        Ok(Audio {
            status: 200,
            content_type: "application/octet-stream".into(),
            bytes: vec![0, 1],
        })
    })?;
    let id = "video_123456789abc123456789abcde";
    let mut job = api.start_video(prompt, |_| Ok(ok(&json!({"id":id,"status":"running"}))))?;
    let state = job.poll(|_| {
        Ok(ok(
            &json!({"id":id,"status":"error","reason":"expired","error":"fixture"}),
        ))
    })?;
    if state != Status::Failed {
        return Err("expired job was not terminal".into());
    }
    let voices = api.voices(|_| {
        Ok(ok(&json!({"models":[{
            "model":"local","name":"Demo","engine":"local","provider":"fixture",
            "available":true,"transports":["webrtc"]
        }]})))
    })?;
    voices.begin(
        "local",
        &json!({"type":"webrtc","sdp":"offer"}),
        None,
        |_| Ok(ok(&json!({"transport":{"type":"webrtc","sdp":"answer"}}))),
    )?;
    println!("8 generation and 2 voice operations checked");
    Ok(())
}

#[cfg(feature = "relay")]
fn session_exchange(api: &Api<'_>) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::api::{Response, session::Input};
    let get = api.contract("session.get")?;
    let session = api.open_session("ses_example", |request| {
        get.exchange(request, |_| {
            Ok(Response {
                status: 200,
                body: Some(json!({"data":{
                    "id":"ses_example","projectID":"example","location":{"directory":"/work"},
                    "cost":0,"time":{"created":1,"updated":1},
                    "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}
                }})),
            })
        })
    })?;
    inventory(api, &session)?;
    interactive_input(api, &session)?;
    transfer(api, &session)?;
    let prompt = api.contract("session.prompt")?;
    let submission = session.submission(
        Input::User,
        json!({
            "id":"msg_example","text":"test","resume":false,"delivery":"queue"
        }),
    )?;
    let (journal, _) = submission.submit(
        |_| true,
        |request| {
            prompt.exchange(request, |_| {
                Ok(Response {
                    status: 200,
                    body: Some(json!({"data":{
                        "id":"msg_example","sessionID":"ses_example","type":"user",
                        "time":{"created":1},"payload":{"text":"test"},"delivery":"queue"
                    }})),
                })
            })
        },
    )?;
    if journal.message() != "msg_example" {
        return Err("unrelated submission".into());
    }
    println!("session reopen and deferred prompt contracts checked");
    Ok(())
}

#[cfg(feature = "relay")]
fn transfer(
    api: &Api<'_>,
    session: &canonic_agent_kit::opencode::api::session::Session<'_>,
) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::api::{
        Response,
        session::transcript::{Disclosure, Kind},
    };
    let export = api.contract("experimental.session.export")?;
    let transfer = session.transcript(true, |request| {
        export.exchange(request, |_| Ok(Response {
            status: 200,
            body: Some(json!({"data":{
                "info":session.info(),
                "messages":[
                    {"id":"msg_a","time":{"created":1},"type":"user","text":"question"},
                    {"id":"msg_b","time":{"created":2},"type":"assistant","agent":"build",
                        "model":{"providerID":"example","id":"chat","variant":"persistent"},
                        "content":[{"type":"reasoning","text":"private"},{"type":"text","text":"answer"}]}
                ]
            }})),
        }))
    })?;
    let markdown = transfer.markdown(1024, |part| match part.kind {
        Kind::User | Kind::Assistant => Disclosure::Include,
        _ => Disclosure::Omit,
    })?;
    if !markdown.contains("answer") || markdown.contains("private") {
        return Err("unexpected transcript disclosure".into());
    }
    println!("session export and Markdown projection checked");
    Ok(())
}

#[cfg(feature = "relay")]
fn interactive_input(
    api: &Api<'_>,
    session: &canonic_agent_kit::opencode::api::session::Session<'_>,
) -> Result<(), Box<dyn Error>> {
    use canonic_agent_kit::opencode::{api::Response, tools::question::Form};
    let form = Form::new(
        session.id(),
        "frm_example",
        "Review",
        json!({"questions":[
            {"header":"Route","question":"Where?","options":[{"label":"Local"}]},
            {"header":"Files","question":"Which files?","multiple":true,
                "options":[{"label":"Code"},{"label":"Tests"}]}
        ]}),
    )?;
    let mut info = form.body().clone();
    info["sessionID"] = session.id().into();
    let create = api.contract("session.form.create")?;
    session.ask(
        &form,
        true,
        |_| true,
        |req| {
            create.exchange(req, |_| {
                Ok(Response {
                    status: 200,
                    body: Some(json!({"data":info})),
                })
            })
        },
    )?;
    let answer = json!({"q0":"Local","q1":["Code","Tests"]});
    form.answers(&answer)?;
    api.input("session.form.reply")?
        .check(&json!({"answer":answer}))?;
    info["state"] = json!({"status":"answered","answer":answer});
    api.output("session.form.get", 200)?
        .check(&json!({"data":info}))?;
    let model = json!({"providerID":"example","id":"group/model","variant":"fast"});
    api.input("session.create")?.check(&json!({
        "id":"ses_child","parentID":session.id(),"agent":"review","model":model
    }))?;
    api.input("session.switchModel")?
        .check(&json!({"model":model}))?;
    let mut composer = json!({"name":"review","text":"test","delivery":"queue",
        "files":[{"uri":"file:///work/code.txt"}],"agents":[{"name":"review"}],"skills":[{"id":"lint"}]});
    api.input("session.command")?.check(&composer)?;
    let prompt = api.input("session.prompt")?;
    if prompt.check(&composer).is_ok() {
        return Err("unexpected command name accepted".into());
    }
    composer
        .as_object_mut()
        .ok_or("invalid composer")?
        .remove("name");
    composer["id"] = "msg_prepared".into();
    prompt.check(&composer)?;
    let media = api.component("Prompt.FileAttachment")?;
    media.check(&json!({"data":"YQ==","mime":"text/plain","source":{"type":"inline"}}))?;
    if media
        .check(&json!({"data":"!","mime":"text/plain","source":{"type":"inline"}}))
        .is_ok()
    {
        return Err("invalid inline data accepted".into());
    }
    println!("form, child, model, command, prompt and attachment contracts checked");
    Ok(())
}
