use super::*;
use canonic_mcp_kit::{
    stdio::{Context, Outcome, Request},
    worker::{Contract, Failure, Frontend, Implementation, SupervisorOptions, wire},
};
use canonic_process_kit::{
    self as process,
    endpoint::{Lease, Root},
    protocol::Identity,
    worker::{Transition, Worker},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct FixtureWorker {
    identity: Identity,
    server: Arc<Server>,
    contract: Contract,
    captures: Arc<AtomicUsize>,
}

impl Worker for FixtureWorker {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn prepare(&self, _: &Transition<'_>) -> process::Result<()> {
        Ok(())
    }
    fn fence(&self, _: &Transition<'_>) -> process::Result<()> {
        Ok(())
    }
    fn retire(&self, _: &Transition<'_>) -> process::Result<()> {
        Ok(())
    }
    fn activate(&self, _: &Transition<'_>) -> process::Result<()> {
        Ok(())
    }
    fn stop(&self, _: Instant) -> process::Result<()> {
        Ok(())
    }
}

impl Implementation for FixtureWorker {
    fn contract(&self) -> &Contract {
        &self.contract
    }
    fn call(&self, request: Request, context: &Context) -> Result<Outcome, Failure> {
        let _engine = crate::policy::engine::enter(Some(self.identity.build.parse().unwrap()));
        Ok(self.server.call_with_update(
            request,
            context,
            Some(&|review, reference| {
                self.captures.fetch_add(1, Ordering::Relaxed);
                let plan = crate::review::mcp::capture_pack_update(review, reference)?;
                let bytes = wire::encode(&plan, 8 * 1024 * 1024).unwrap();
                Ok(wire::decode(&bytes, 8 * 1024 * 1024).unwrap())
            }),
        ))
    }
}

fn modern_update(id: i64, state: Option<Value>, answer: Option<Value>) -> Value {
    let mut request = super::super::super::modern(id, json!({}), state, answer);
    request["params"]["name"] = json!("pack_update");
    request
}

struct ReplacementFixture {
    transport: Transport,
    project: Project,
    source: PathBuf,
    frontend: Arc<Frontend>,
    server: Arc<Server>,
    contract: Contract,
}

fn prepare_replacement(
    lease: Lease,
    identity: &Identity,
    captures: &Arc<AtomicUsize>,
) -> ReplacementFixture {
    let budget = Duration::from_millis(100);
    let mut fixture = None;
    let (transport, project, source) = fresh_with_transport(
        false,
        VERSION,
        &json!({"elicitation":{"form":{}}}),
        crate::policy::MAX_DOCUMENT_BYTES,
        |server| {
            let server = Arc::new(server);
            let review = server.review();
            let catalog = crate::mcp::catalog(review.agent.as_deref()).unwrap();
            let options =
                crate::mcp::project_options(&crate::mcp::tests::test_options(), String::new())
                    .unwrap();
            let contract = Contract::new(&catalog, &options, json!({}), 1024).unwrap();
            let frontend = Frontend::new(
                lease,
                identity.clone(),
                Arc::new(FixtureWorker {
                    identity: Identity::new(identity.build.clone(), wire::VERSION, vec![]).unwrap(),
                    server: server.clone(),
                    contract: contract.clone(),
                    captures: captures.clone(),
                }),
                SupervisorOptions {
                    preparation: budget,
                    activation: budget,
                    cleanup: budget,
                    capacity: options.lanes.iter().map(|lane| lane.capacity).sum(),
                    history: 8,
                    history_bytes: 64 * 1024,
                },
                8 * 1024 * 1024,
                8,
            )
            .unwrap();
            fixture = Some((frontend.clone(), server.clone(), contract));
            let options = canonic_mcp_kit::stdio::Options {
                worker: Some(frontend),
                ..options
            };
            Transport::with_runner(move |input, output| {
                canonic_mcp_kit::stdio::serve(server, Arc::new(catalog), input, output, &options)
                    .map_err(crate::mcp::ServeError::Transport)
            })
        },
    );
    let (frontend, server, contract) = fixture.unwrap();
    let mut pack: Value =
        serde_json::from_slice(&std::fs::read(source.join("pack.yml")).unwrap()).unwrap();
    pack["engines"]["shield"] = json!(">=0.1.0");
    publish(&source, &[("pack.yml", pack.to_string())]);
    let proposal = transport.call(
        json!(10),
        "pack_add",
        &json!({"reference":"fixture/acme/settings"}),
    );
    approve(&transport, 11, &proposal);
    pack["version"] = json!("1.1.0");
    pack["engines"]["shield"] = json!(">=999.0.0");
    pack["variables"]["target"] =
        json!({"type":"string","description":"Required target","required":true});
    publish(&source, &[("new.yml", pack.to_string())]);

    ReplacementFixture {
        transport,
        project,
        source,
        frontend,
        server,
        contract,
    }
}

#[test]
fn captured_update_pins_implementation_until_modern_settings_are_answered() {
    let directory = tempfile::tempdir().unwrap();
    let root = Root::explicit(directory.path().join("f")).unwrap();
    let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let identity = Identity::new(env!("CARGO_PKG_VERSION").into(), wire::VERSION, vec![]).unwrap();
    let captures = Arc::new(AtomicUsize::new(0));
    let ReplacementFixture {
        transport,
        project,
        source,
        frontend,
        server,
        contract,
    } = prepare_replacement(lease, &identity, &captures);

    let revision = project.revision();
    let count = proposals(&project);
    let replace = |sequence, build: &str| {
        frontend.replace(
            &canonic_mcp_kit::worker::Request {
                frontend: identity.manager_id.clone(),
                sequence,
                selection: canonic_mcp_kit::worker::Selection {
                    key: "acme-update".into(),
                    build: build.into(),
                    protocol: wire::VERSION,
                    requires: vec![],
                },
            },
            |_| {
                Ok(Arc::new(FixtureWorker {
                    identity: Identity::new(build.into(), wire::VERSION, vec![]).unwrap(),
                    server: server.clone(),
                    contract: contract.clone(),
                    captures: captures.clone(),
                }))
            },
            |_| Ok(()),
        )
    };
    assert_eq!(
        replace(1, "999.0.0").unwrap().phase,
        canonic_mcp_kit::worker::Phase::Replaced
    );
    let form = transport.request(&modern_update(12, None, None));
    assert_eq!(form["result"]["resultType"], "input_required", "{form}");
    assert_eq!(captures.load(Ordering::Relaxed), 1);
    assert_eq!(frontend.status().unwrap().held, 1);
    assert!(matches!(
        replace(2, "999.1.0"),
        Err(canonic_mcp_kit::worker::Error::Process(
            process::Error::HandoverBusy
        ))
    ));
    assert_eq!(frontend.status().unwrap().active.unwrap().build, "999.0.0");
    let key =
        form["result"]["inputRequests"]["settings"]["params"]["requestedSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap();
    let mut values = json!({});
    values[key] = json!("src");
    std::fs::remove_file(source.join("catalog.json")).unwrap();
    std::fs::remove_file(source.join("new.yml")).unwrap();
    let prepared = transport.request(&modern_update(
        13,
        Some(form["result"]["requestState"].clone()),
        Some(json!({"settings":{"action":"accept","content":values}})),
    ));
    assert!(data(&prepared)["error"].is_null(), "{prepared}");
    assert_eq!(data(&prepared)["data"]["status"], "pending", "{prepared}");
    assert_eq!(project.revision(), revision);
    assert_eq!(proposals(&project), count + 1);
    assert_eq!(captures.load(Ordering::Relaxed), 1);
    assert_eq!(frontend.status().unwrap().held, 0);
    assert_eq!(
        replace(3, "999.1.0").unwrap().phase,
        canonic_mcp_kit::worker::Phase::Replaced
    );
    approve(&transport, 14, &prepared);
    let shown = transport.call(
        json!(15),
        "pack_show",
        &json!({"reference":"acme/settings"}),
    );
    assert_eq!(data(&shown)["data"]["pack"]["version"], "1.1.0", "{shown}");
}
