use super::{Binding, Phase, Source, Work, binding, run};
use canonic_agent_kit::{
    acp::{Client, Event, Update},
    dispatch::runs::roster::{
        Cause, Item, Kind, Roster,
        antigravity::{Commands, T3_SILENCE},
        release::Loaded,
    },
    relay,
};
use serde_json::json;
use std::time::Duration;

fn live(binding: &Binding) -> Loaded<'_> {
    Loaded {
        binding,
        session: 42,
        generation: 3,
        native: "conversation",
    }
}

fn command(id: &str, awaited: bool) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Command,
        label: "Build".into(),
        awaited,
    }
}

fn connected() -> Client {
    let mut client = Client::default();
    let frame = client
        .initialize(
            &relay::Client {
                name: "test",
                version: "1",
            },
            json!({}),
        )
        .expect("initialize");
    client
        .receive(json!({"jsonrpc":"2.0","id":frame["id"],"result":
        {"protocolVersion":1,"agentCapabilities":{}}}))
        .expect("reply");
    client
}

fn update(client: &mut Client, session: &str, id: &str, status: &str) -> Update {
    let event=client.receive(json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId":session,"update":{"sessionUpdate":"tool_call_update","toolCallId":id,"status":status}
    }})).expect("update");
    let Event::Update(update) = event else {
        panic!("tool update")
    };
    update
}

#[test]
fn release_and_reacquire_the_exact_earlier_command_then_finish_during_a_new_prompt() {
    let host = binding();
    let live = live(&host);
    let mut roster = Roster::new(host.clone(), live.session).unwrap();
    let mut commands = Commands::new(live, T3_SILENCE).unwrap();
    let previous = run(3, Source::Task(0), Phase::Terminal);
    let later = run(4, Source::Task(0), Phase::Active);
    let start = Duration::ZERO;
    let mut client = connected();
    {
        let mut edit = commands.edit(live, &mut roster).unwrap();
        edit.register(2, previous, command("call_a", true), start)
            .unwrap();
        edit.register(5, later, command("call_b", true), start)
            .unwrap();
        edit.wait("conversation/task-2", false, start, |job| {
            job.item.id == "call_a"
        })
        .unwrap();
    }
    assert_eq!(roster.work(&[previous, later]).unwrap(), [Work::Awaited(4)]);
    let next = Duration::from_secs(30);
    commands
        .edit(live, &mut roster)
        .unwrap()
        .wait("task-2", true, next, |job| job.owner == 3)
        .unwrap();
    let history = [previous, later];
    assert_eq!(
        roster.work(&history).unwrap(),
        [Work::Awaited(3), Work::Awaited(4)]
    );
    let failed = update(&mut client, "conversation", "call_a", "failed");
    {
        let mut edit = commands.edit(live, &mut roster).unwrap();
        assert!(edit.observe(&failed, next).unwrap());
        assert!(!edit.observe(&failed, next).unwrap());
        for name in [
            "task-2",
            "conversation/task-2",
            "another/task-5",
            "task-005",
            "task-+5",
            "task-",
            "task-3",
            "task-5/extra",
        ] {
            assert!(
                edit.wait(name, true, next, |_| panic!("cannot guess"))
                    .is_err()
            );
        }
        assert!(
            edit.register(2, later, command("replacement", true), next)
                .is_err()
        );
        assert!(
            edit.register(6, later, command("call_a", true), next)
                .is_err()
        );
    }
    assert_eq!(roster.work(&history).unwrap(), [Work::Awaited(4)]);
    let completed = update(&mut client, "conversation", "call_b", "completed");
    assert!(
        commands
            .edit(live, &mut roster)
            .unwrap()
            .observe(&completed, next)
            .unwrap()
    );
    assert_eq!(roster.jobs().count(), 0);
}

#[test]
fn only_progress_for_the_right_call_renews_a_hold_and_expiry_allows_a_later_wait() {
    let host = binding();
    let live = live(&host);
    let mut roster = Roster::new(host.clone(), 42).unwrap();
    let mut commands = Commands::new(live, T3_SILENCE).unwrap();
    let origin = run(7, Source::Task(1), Phase::Terminal);
    let mut client = connected();
    let delta = Duration::from_secs(12);
    {
        let mut edit = commands.edit(live, &mut roster).unwrap();
        edit.register(8, origin, command("slow", true), Duration::ZERO)
            .unwrap();
        edit.register(9, origin, command("chatty", true), Duration::ZERO)
            .unwrap();
        let progress = update(&mut client, "conversation", "chatty", "in_progress");
        let unrelated = update(&mut client, "conversation", "other", "in_progress");
        assert!(!edit.observe(&progress, delta).unwrap());
        assert!(!edit.observe(&unrelated, delta).unwrap());
        assert!(edit.expire(Duration::ZERO).is_err());
        assert_eq!(edit.expire(T3_SILENCE).unwrap(), 1);
    }
    assert_eq!(roster.jobs().next().unwrap().item.id, "chatty");
    let later = Duration::from_hours(3);
    {
        let mut edit = commands.edit(live, &mut roster).unwrap();
        assert_eq!(edit.expire(later).unwrap(), 1);
        assert!(edit.wait("task-8", true, later, |_| false).is_err());
        edit.wait("conversation/task-8", true, later, |job| {
            job.item.id == "slow"
        })
        .unwrap();
        assert_eq!(edit.expire(later + delta).unwrap(), 0);
    }
    assert_eq!(roster.work(&[origin]).unwrap(), [Work::Awaited(7)]);
}

#[test]
fn rebind_foreign_session_or_lost_command_cannot_reactivate_a_wait() {
    let host = binding();
    let live = live(&host);
    let mut roster = Roster::new(host.clone(), 42).unwrap();
    let now = Duration::ZERO;
    let mut commands = Commands::new(live, T3_SILENCE).unwrap();
    let first = run(1, Source::Task(1), Phase::Terminal);
    let mut other = Roster::new(host.clone(), 9).unwrap();
    assert!(commands.edit(live, &mut other).is_err());
    assert!(
        commands
            .edit(
                Loaded {
                    generation: 4,
                    ..live
                },
                &mut roster
            )
            .is_err()
    );
    let foreign = update(&mut connected(), "different", "tool", "completed");
    {
        let mut edit = commands.edit(live, &mut roster).unwrap();
        edit.register(3, first, command("tool", false), now)
            .unwrap();
        edit.wait("task-3", true, now, |_| true).unwrap();
        assert!(edit.observe(&foreign, now).is_err());
    }
    roster.lost("tool", first, Cause::ProviderExit).unwrap();
    let mut edit = commands.edit(live, &mut roster).unwrap();
    assert!(edit.wait("task-3", true, now, |_| true).is_err());
    assert!(edit.expire(T3_SILENCE).is_err());
    assert_eq!(roster.work(&[first]).unwrap(), [Work::Lost(1)]);
}
