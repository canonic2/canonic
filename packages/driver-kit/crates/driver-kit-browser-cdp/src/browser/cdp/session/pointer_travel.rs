//! Opt-in natural mouse movement. Without it, nothing here waits, and a drag sends
//! its ten plain steps.
use super::*;
use crate::browser::page::{Action, Locator};
use crate::motion::{self, Motion, Step};

/// One movement across the document it started in.
struct Journey {
    page: Reference,
    frame: Reference,
    steps: Vec<Step>,
    began: Instant,
}

impl Worker {
    /// Whether the page's context asks for natural movement. A person who controls
    /// the browser through the viewer already moves the mouse naturally.
    pub(super) fn natural(&self, page: Reference) -> bool {
        let context = self
            .index
            .list(Kind::Page)
            .into_iter()
            .find(|(reference, _)| *reference == page)
            .and_then(|(_, context)| context);
        context
            .and_then(|context| self.context_layout.get(&context))
            .is_some_and(|options| options.pointer_motion == Motion::Natural)
            && !self.shared.control.viewed()
    }

    /// Move the mouse to a point as a person would, when the context asks for it.
    pub(super) async fn travel(
        &mut self,
        id: Uuid,
        page: Reference,
        to: (f64, f64),
        deadline: Instant,
    ) -> Result<(), Error> {
        if !self.natural(page) {
            return Ok(());
        }
        // One journal entry covers the whole movement.
        self.condition_probes
            .insert(id, conditions::Probe::default());
        let result = self.follow(id, page, to, deadline).await;
        self.condition_probes.remove(&id);
        self.inputs.held.retain(|_, held| !held.empty());
        result
    }

    async fn follow(
        &mut self,
        id: Uuid,
        page: Reference,
        to: (f64, f64),
        deadline: Instant,
    ) -> Result<(), Error> {
        let mut at = self
            .pointer_positions
            .get(&page)
            .copied()
            .unwrap_or_default();
        let journey = self.journey(page, at, to)?;
        for index in 0..journey.steps.len() {
            let Some(next) = self.due(id, &journey, index, deadline).await? else {
                continue;
            };
            let moved = self
                .mouse_event(id, page, "mouseMoved", next, None, 0, None, deadline)
                .await;
            if let Err(error) = moved {
                // A held button is released where the mouse is, not where it was going.
                self.pointer_positions.insert(page, at);
                return Err(error);
            }
            at = next;
        }
        self.underway(id, &journey, deadline)
    }

    fn journey(&self, page: Reference, from: (f64, f64), to: (f64, f64)) -> Result<Journey, Error> {
        Ok(Journey {
            page,
            frame: self.index.page_frame(page, None).map_err(resource_error)?,
            steps: motion::natural([from.0, from.1], [to.0, to.1]),
            began: Instant::now(),
        })
    }

    /// Whether the input may go on. The movement can make the page navigate, and
    /// what follows was meant for the document it started in.
    fn underway(&self, id: Uuid, journey: &Journey, deadline: Instant) -> Result<(), Error> {
        self.observation_ready(id, deadline)?;
        if self.index.page_frame(journey.page, None).ok() != Some(journey.frame) {
            return Err("STALE_REFERENCE".into());
        }
        Ok(())
    }

    /// Wait until a step is due. A late one gives way to the step after it.
    async fn due(
        &mut self,
        id: Uuid,
        journey: &Journey,
        index: usize,
        deadline: Instant,
    ) -> Result<Option<(f64, f64)>, Error> {
        let step = journey.steps[index];
        self.input_pause(id, journey.began + step.after, deadline)
            .await?;
        self.underway(id, journey, deadline)?;
        let late = |next: &Step| journey.began.elapsed() >= next.after;
        if journey.steps.get(index + 1).is_some_and(late) {
            return Ok(None);
        }
        Ok(Some((step.at[0], step.at[1])))
    }

    /// Move the pressed mouse from `at` to a drag's target, keeping in `at` how far
    /// it came.
    pub(super) async fn drag_along(
        &mut self,
        id: Uuid,
        page: Reference,
        session: &str,
        at: &mut (f64, f64),
        to: (f64, f64),
        deadline: Instant,
    ) -> Result<(), Error> {
        let from = *at;
        if !self.natural(page) {
            for step in 1..=10 {
                let t = f64::from(step) / 10.;
                let next = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                self.drag_step(id, session, at, next, deadline).await?;
            }
            return Ok(());
        }
        let journey = self.journey(page, from, to)?;
        self.condition_probes
            .insert(id, conditions::Probe::default());
        let result = async {
            for index in 0..journey.steps.len() {
                if let Some(next) = self.due(id, &journey, index, deadline).await? {
                    self.drag_step(id, session, at, next, deadline).await?;
                }
            }
            self.underway(id, &journey, deadline)
        }
        .await;
        self.condition_probes.remove(&id);
        result
    }

    async fn drag_step(
        &mut self,
        id: Uuid,
        session: &str,
        at: &mut (f64, f64),
        next: (f64, f64),
        deadline: Instant,
    ) -> Result<(), Error> {
        self.call(
            id,
            Some(session),
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":next.0,"y":next.1,"button":"left","buttons":1}),
            deadline,
        )
        .await?;
        *at = next;
        Ok(())
    }

    /// Guard the frames around an element, and travel to it first when the context
    /// asks for it. The page can react to the movement, so the action still finds
    /// and checks the element itself afterwards.
    #[expect(
        clippy::too_many_arguments,
        reason = "One owned action transaction carries its exact scope and cleanup group"
    )]
    pub(super) async fn approach(
        &mut self,
        id: Uuid,
        page: Reference,
        scope: &page::Scope,
        locator: &Locator,
        action: &Action,
        force: bool,
        group: &str,
        ancestors: &mut Vec<page::Scope>,
        deadline: Instant,
    ) -> Result<(), Error> {
        self.ancestor_guards(id, page, scope, action, force, group, ancestors, deadline)
            .await?;
        if !action.uses_pointer() || !self.natural(page) {
            return Ok(());
        }
        let target = self
            .action_target(id, scope, locator, action, force, group, deadline)
            .await;
        // The action itself reports an element it can't use, or one that needs nothing.
        let Ok(Some(object)) = target else {
            return Ok(());
        };
        let point = self.action_point(id, page, scope, &object, deadline).await;
        // The mouse crosses other elements on its way, which the guards would refuse.
        // Take every guard off, even after one that stays.
        let mut stuck = None;
        for guarded in ancestors.iter().chain([scope]) {
            if let Err(error) = self.release_action_group(guarded, group).await
                && error.code == "ACTION_CLEANUP_PENDING"
            {
                stuck = Some(error);
            }
        }
        if let Some(error) = stuck {
            return Err(error);
        }
        ancestors.clear();
        if let Ok(point) = point {
            self.travel(id, page, point, deadline).await?;
        }
        self.ancestor_guards(id, page, scope, action, force, group, ancestors, deadline)
            .await
    }
}
