//! Run the same trusted fixture as the suite host, without a test suite.

use canonic_driver_kit_program::{
    error,
    isolation::{Applied, Findings, Prepared, Violation},
};
use canonic_workflow_kit_engine::{
    Action, Capability, Completion, Dispatch, Language, Map, Source, Workflow,
};
use canonic_workflow_kit_runner::{
    Host, Outcome, Runner, Work,
    programs::{Program, Report},
};
use serde_json::json;
use std::{collections::BTreeMap, io};
use tokio::{sync::watch, time::Instant};

struct Packing(tempfile::TempDir);

impl Packing {
    fn launch(
        &self,
        request: Dispatch,
        deadline: Option<Instant>,
        cancelled: watch::Receiver<bool>,
    ) -> io::Result<Work<error::Result<Report>>> {
        // This fixture is literal and bundled. A general host must prepare a
        // sandbox and authorize each executable and its environment.
        let Action::Script {
            language,
            source: Source::Inline(_),
            interpreter,
            ..
        } = &request.action
        else {
            return Err(io::Error::other("unexpected action"));
        };
        let binary = match (language, interpreter.as_str()) {
            (Language::Python, "python3") if cfg!(windows) => "python",
            (Language::Python, "python3") => "python3",
            (Language::Node, "node") => "node",
            _ => return Err(io::Error::other("unexpected interpreter")),
        };
        let program = Program::prepare(request.action, self.0.path(), &BTreeMap::new())
            .map_err(io::Error::other)?;
        let mut argv = program.argv().to_vec();
        argv[0] = binary.into();
        let launch = Prepared {
            argv,
            env: ["PATH", "SystemRoot", "PATHEXT"]
                .into_iter()
                .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
                .collect(),
            cwd: self.0.path().to_owned(),
            applied: Applied {
                tier: "environment",
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: None,
            },
            findings: Findings::default(),
            monitor: None,
            proxy: None,
            container: None,
        };
        Ok(Work::Pending(Box::pin(program.execute(
            launch,
            deadline.expect("script deadline"),
            cancelled,
        ))))
    }
}

impl Host for Packing {
    type Job = error::Result<Report>;
    type Error = io::Error;

    fn dispatch(
        &mut self,
        request: Dispatch,
        deadline: Option<Instant>,
        cancelled: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<Work<Self::Job>, Self::Error>> + Send {
        std::future::ready(self.launch(request, deadline, cancelled))
    }

    fn finish(&mut self, _: usize, job: Self::Job) -> Result<Completion, Self::Error> {
        let report = job.map_err(|e| io::Error::other(e.message))?;
        assert_eq!(report.outcome.violations, Vec::<Violation>::new());
        if report.argv[0] == "node" {
            assert_eq!(
                String::from_utf8_lossy(&report.outcome.stdout).trim(),
                "Preparing labels"
            );
        }
        Ok(report.completion)
    }
}

#[tokio::test]
async fn portable_scripts() -> Result<(), Box<dyn std::error::Error>> {
    let plan = Workflow::parse(include_str!("../../../workflow-kit/examples/portable.yml"))?;
    let run = plan.start(Map::new(), &[Capability::Python, Capability::Node].into())?;
    let mut host = Packing(tempfile::tempdir()?);
    let result = Runner::default().run(run, &mut host).await?;
    assert_eq!(
        result,
        Outcome::Complete(json!({"labels":[
            {"item":"milk","count":4},{"item":"tea","count":3}
        ]}))
    );
    assert!(host.0.path().read_dir()?.next().is_none());
    Ok(())
}
