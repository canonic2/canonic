use super::{Item, Outcome, Phase, Schedule, active, draft, target};
use canonic_agent_kit::dispatch::queue::routing::Fallback;

fn holds(queue: &Schedule) -> Vec<(u64, bool)> {
    queue.items().map(|item| (item.id(), item.held())).collect()
}

#[test]
fn a_missed_send_retains_only_the_holds_the_host_kept_through_restart() {
    for fallback in [Fallback::Preserve, Fallback::Release] {
        let (mut thread, mut queue, turn) = active();
        let other = queue.enqueue(1).unwrap();
        let id = queue.enqueue(1).unwrap();
        queue.pause();
        let resolve = |item: Item| {
            assert_eq!(item.id(), id);
            Ok((target("agent"), draft("held follow-up")))
        };
        assert!(queue.offer_steer(&thread, turn, id, resolve).is_err());
        let (offer, _) = queue
            .promote_steer(&thread, turn, id, Phase::Running, fallback, resolve)
            .unwrap()
            .unwrap();
        thread.finish(turn, None, None).unwrap();
        let snapshot = serde_json::to_vec(&queue.snapshot()).unwrap();
        let mut restored =
            Schedule::recover(serde_json::from_slice(&snapshot).unwrap(), &thread).unwrap();
        assert!(
            restored
                .begin(&mut thread, false, |_| panic!("pending receipt"))
                .unwrap()
                .is_none()
        );
        restored.settle_steer(offer, Outcome::Declined).unwrap();
        let next = restored.begin(&mut thread, false, resolve).unwrap();
        if fallback == Fallback::Release {
            assert_eq!(next.unwrap().draft.text, "held follow-up");
            assert_eq!(holds(&restored), [(other, true)]);
        } else {
            assert!(next.is_none());
            assert_eq!(holds(&restored), [(other, true), (id, true)]);
        }
    }
}

#[test]
fn a_provider_that_already_ended_does_not_receive_a_steer() {
    let (thread, mut queue, turn) = active();
    let other = queue.enqueue(1).unwrap();
    let id = queue.enqueue(1).unwrap();
    queue.pause();
    let promote = |q: &mut Schedule, fallback| {
        q.promote_steer(&thread, turn, id, Phase::Finishing, fallback, |_| {
            Ok((target("agent"), draft("explicit")))
        })
    };
    assert!(promote(&mut queue, Fallback::Preserve).unwrap().is_none());
    assert_eq!(holds(&queue), [(other, true), (id, true)]);
    assert!(promote(&mut queue, Fallback::Release).unwrap().is_none());
    assert_eq!(holds(&queue), [(id, false), (other, true)]);
}

#[test]
fn an_invalid_selection_never_releases_and_a_later_stop_wins() {
    let (mut thread, mut queue, turn) = active();
    let id = queue.enqueue(1).unwrap();
    queue.pause();
    let release = Fallback::Release;
    assert!(
        queue
            .promote_steer(&thread, turn, id, Phase::Running, release, |_| Ok((
                target("foreign"),
                draft("explicit")
            )))
            .is_err()
    );
    assert!(
        queue
            .promote_steer(&thread, turn, id, Phase::Maintenance, release, |_| panic!(
                "no authorization"
            ))
            .is_err()
    );
    assert_eq!(holds(&queue), [(id, true)]);
    let (offer, _) = queue
        .promote_steer(&thread, turn, id, Phase::Running, release, |_| {
            Ok((target("agent"), draft("explicit")))
        })
        .unwrap()
        .unwrap();
    queue.pause();
    thread.begin_stop(turn).unwrap();
    queue.settle_steer(offer, Outcome::Declined).unwrap();
    assert!(
        queue
            .promote_steer(&thread, turn, id, Phase::Finishing, release, |_| panic!())
            .is_err()
    );
    assert_eq!(holds(&queue), [(id, true)]);
}
