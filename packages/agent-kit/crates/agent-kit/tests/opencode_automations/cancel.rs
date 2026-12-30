use super::{Value, json};
use canonic_agent_kit::opencode::api::{
    Error,
    automation::cancel::{self, Child, Decision, Drain, Host, Limit, Outcome, Snapshot, State},
    session::subagent::completion::Work,
};
use std::{cell::Cell, collections::BTreeSet, rc::Rc};

const PARENT: &str = "ses_parent";
const CHILD: &str = "ses_child";

fn child(id: &str, parent: &str) -> Value {
    json!({"id":id,"parentID":parent,"projectID":"project","location":{"directory":"/work"}})
}

#[test]
fn subtree_intake_holds_a_child_but_quietly_cancelled_work_is_not_finished() {
    let info = child(CHILD, PARENT);
    let descendants = [child("ses_nested", CHILD)];
    let pending = [json!({"sessionID":"ses_nested","type":"user","delivery":"queue"})];
    let mut state = Snapshot {
        child: Some(Child {
            info: &info,
            work: Work {
                descendants: &descendants,
                inbox: &pending,
                ..Work::default()
            },
        }),
        ..Snapshot::default()
    };
    assert!(matches!(
        state.decide(PARENT, CHILD),
        Ok(Decision::StopTree(_))
    ));
    assert!(matches!(
        state.decide("ses_other", CHILD),
        Ok(Decision::Settled(Outcome::Missing))
    ));
    state.child.as_mut().unwrap().work.inbox = &[];
    assert!(matches!(
        state.decide(PARENT, CHILD),
        Ok(Decision::Settled(Outcome::Idle))
    ));
    let reports =
        [json!({"sessionID":PARENT,"type":"synthetic","payload":{"metadata":{"childID":CHILD}}})];
    state.inbox = &reports;
    assert!(matches!(
        state.decide(PARENT, CHILD),
        Ok(Decision::Settled(Outcome::Finished))
    ));
    let jobs = [json!({"id":"job","kind":"shell","status":"cancelled","sessionID":PARENT})];
    state.jobs = &jobs;
    assert!(matches!(
        state.decide(PARENT, "job"),
        Ok(Decision::Settled(Outcome::Missing))
    ));
    for excluded in [
        child("ses_aut_trial", PARENT),
        json!({"id":"ses_worker","parentID":PARENT,
              "metadata":{"codemodeAgent":{"childID":"ses_worker","structured":true}}}),
    ] {
        let snapshot = Snapshot {
            child: Some(Child {
                info: &excluded,
                work: Work::default(),
            }),
            ..Snapshot::default()
        };
        let id = excluded["id"].as_str().unwrap();
        assert!(matches!(
            snapshot.decide(PARENT, id),
            Ok(Decision::Settled(Outcome::Missing))
        ));
    }
}

struct Caller {
    jobs: Vec<Value>,
    info: Value,
    inbox: Vec<Value>,
    reads: Vec<String>,
}

impl Host for Caller {
    fn snapshot(&mut self, caller: &str, id: &str) -> Result<Snapshot<'_>, Error> {
        assert_eq!(caller, PARENT);
        self.reads.push(id.into());
        Ok(Snapshot {
            jobs: &self.jobs,
            inbox: &self.inbox,
            child: Some(Child {
                info: &self.info,
                work: Work {
                    active: &[CHILD],
                    ..Work::default()
                },
            }),
        })
    }
    fn quiet(&mut self, job: &Value) -> Result<bool, Error> {
        assert_eq!(job["id"], "one");
        self.jobs[1]["status"] = "completed".into();
        Ok(true)
    }
    fn stop(&mut self, info: &Value) -> Result<(), Error> {
        assert_eq!(info, &self.info);
        self.inbox.push(
            json!({"type":"synthetic","sessionID":PARENT,"payload":{"metadata":{"childID":CHILD}}}),
        );
        Ok(())
    }
}

#[test]
fn each_distinct_target_is_read_fresh_and_a_racing_final_report_wins() {
    let mut host = Caller {
        jobs: ["one", "two"]
            .map(|id| json!({"id":id,"kind":"shell","sessionID":PARENT,"status":"running"}))
            .to_vec(),
        info: child(CHILD, PARENT),
        inbox: Vec::new(),
        reads: Vec::new(),
    };
    for invalid in [
        json!({"ids":[]}),
        json!({"ids":["one",false]}),
        json!({"ids":["one","two","three"]}),
    ] {
        assert!(cancel::run(PARENT, &invalid, 2, &mut host, |_, _| panic!()).is_err());
    }
    assert_eq!(host.reads, Vec::<String>::new());
    let plan = host
        .snapshot(PARENT, "one")
        .unwrap()
        .decide(PARENT, "one")
        .unwrap();
    assert!(plan.quiet_operation(PARENT, &json!([])).is_err());
    assert!(plan.quiet_operation("ses_other", &json!([])).is_err());
    host.reads.clear();
    let input = json!({"ids":["one","one","two",CHILD,"missing"]});
    let mut reports = Vec::new();
    cancel::run(PARENT, &input, 5, &mut host, |id, state| {
        reports.push((id.to_owned(), state));
    })
    .unwrap();
    assert_eq!(host.reads, ["one", "two", CHILD, CHILD, "missing"]);
    assert_eq!(
        reports,
        [
            ("one".into(), Outcome::Cancelled),
            ("two".into(), Outcome::Finished),
            (CHILD.into(), Outcome::Finished),
            ("missing".into(), Outcome::Missing)
        ]
    );
}

struct Hold(Rc<Cell<usize>>);
impl Drop for Hold {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[derive(Default)]
struct Tree {
    held: Rc<Cell<usize>>,
    late: bool,
    pending: bool,
    stuck: bool,
    stopped: Vec<String>,
    quiet: Vec<String>,
    blocked: BTreeSet<String>,
    unexpected: Option<Value>,
}

impl Drain for Tree {
    type Guard = Hold;
    fn hold(&mut self, session: &Value) -> Result<Hold, Error> {
        let id = session["id"].as_str().ok_or(Error::Response)?;
        assert!(self.blocked.insert(id.into()));
        self.held.set(self.held.get() + 1);
        Ok(Hold(self.held.clone()))
    }
    fn read(&mut self, session: &Value) -> Result<State, Error> {
        let mut children = vec![];
        let mut inbox = vec![];
        if session["id"] == CHILD {
            if let Some(row) = self.unexpected.take() {
                children.push(row);
            }
            if self.late {
                children.push(child("ses_late", CHILD));
            }
            if self.pending {
                inbox.push(json!({"id":"msg_new","sessionID":CHILD}));
            }
        }
        Ok(State {
            session: session.clone(),
            children,
            inbox,
            active: self.stuck,
        })
    }
    fn discard(&mut self, _: &Value, item: &Value) -> Result<(), Error> {
        assert_eq!(item["id"], "msg_new");
        self.pending = false;
        Ok(())
    }
    fn quiet_jobs(&mut self, session: &Value) -> Result<(), Error> {
        let id = session["id"].as_str().ok_or(Error::Response)?;
        self.quiet.push(id.into());
        Ok(())
    }
    fn interrupt_and_wait(&mut self, session: &Value) -> Result<(), Error> {
        if self.late {
            assert_eq!(self.held.get(), 2);
        } else {
            self.late = true;
            self.pending = true;
        }
        let id = session["id"].as_str().ok_or(Error::Response)?;
        self.stopped.push(id.into());
        Ok(())
    }
}

#[test]
fn tree_stop_revisits_late_intake_and_releases_guards_even_when_bounded() {
    let info = child(CHILD, PARENT);
    let bound = Limit {
        sessions: 2,
        rounds: 2,
    };
    let mut host = Tree::default();
    cancel::stop_tree(PARENT, &info, bound, &mut host).unwrap();
    assert_eq!(host.stopped, [CHILD, "ses_late", CHILD]);
    assert_eq!(
        host.quiet,
        [CHILD, CHILD, "ses_late", "ses_late", CHILD, CHILD]
    );
    assert_eq!(host.held.get(), 0);
    assert!(!host.pending);
    let mut stuck = Tree {
        stuck: true,
        ..Tree::default()
    };
    assert!(cancel::stop_tree(PARENT, &info, bound, &mut stuck).is_err());
    assert_eq!(stuck.held.get(), 0);
    let mut limited = Tree::default();
    assert!(
        cancel::stop_tree(
            PARENT,
            &info,
            Limit {
                sessions: 1,
                ..bound
            },
            &mut limited
        )
        .is_err()
    );
    assert_eq!(limited.held.get(), 0);
    assert!(cancel::stop_tree("ses_other", &info, bound, &mut Tree::default()).is_err());
    let mut cyclic = Tree {
        unexpected: Some(child(PARENT, CHILD)),
        ..Tree::default()
    };
    assert!(cancel::stop_tree(PARENT, &info, bound, &mut cyclic).is_err());
    assert_eq!(cyclic.held.get(), 0);
    assert_eq!(cyclic.stopped, Vec::<String>::new());
    assert!(!cyclic.blocked.contains(PARENT));
}
