//! Opt-in natural mouse movement before an action. Without it, nothing here
//! sends a command or waits.
use super::input::move_to;
use super::*;
use crate::browser::{
    lifecycle::Resource,
    objects::ObjectRef,
    page::{Action, Locator},
};
use canonic_driver_kit_core::motion::{self, Motion, Step};

impl Host {
    /// Whether the page's context asks for natural movement. A person who controls
    /// the browser through the viewer already moves the mouse naturally.
    pub(super) fn natural(&self, page: Reference) -> bool {
        let asked = {
            let state = self.state.lock().expect("Browser owner");
            state
                .ancestor(page, Kind::Context)
                .and_then(|context| state.context_options.get(&context))
                .is_some_and(|options| options.pointer_motion == Motion::Natural)
        };
        asked && self.authority.status(std::time::Instant::now())["owner"] != "viewer"
    }

    /// Move the mouse to a point as a person would, when the context asks for it.
    /// `allowed` decides before each step whether the input may go on.
    pub(super) async fn travel(
        &self,
        page: Reference,
        to: [f64; 2],
        deadline: Instant,
        allowed: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.natural(page) {
            return Ok(());
        }
        let wire = self.wire(page, Kind::Page)?;
        let from = {
            let inputs = self.inputs.lock().expect("Browser input");
            inputs.pointers.get(&page).copied().unwrap_or_default()
        };
        let steps = motion::natural(from, to);
        let began = Instant::now();
        for (index, step) in steps.iter().enumerate() {
            tokio::time::sleep_until((began + step.after).min(deadline)).await;
            // When late, go on from where the mouse should be by now.
            let late = |next: &Step| began.elapsed() >= next.after;
            if steps.get(index + 1).is_some_and(late) {
                continue;
            }
            allowed()?;
            let movement = move_to(step.at[0], step.at[1], 1);
            self.native_input(page, &wire, &movement, deadline).await?;
            self.pointer_at(page, step.at);
        }
        allowed()
    }

    /// Remember where the mouse is, so that the next movement starts there.
    pub(super) fn pointer_at(&self, page: Reference, at: [f64; 2]) {
        let mut inputs = self.inputs.lock().expect("Browser input");
        inputs.pointers.insert(page, at);
    }

    /// Travel to an element before its action, when the context asks for it. The
    /// action still finds and checks the element itself afterwards, and reports
    /// one that can't be measured here. Returns where a drag leaves the mouse.
    #[expect(
        clippy::too_many_arguments,
        reason = "The movement shares the exact scope and admission of its action"
    )]
    pub(super) async fn approach(
        &self,
        page: Reference,
        scope: &Resource,
        locator: &Locator,
        action: &Action,
        force: bool,
        deadline: Instant,
        allowed: impl Fn() -> Result<(), Error>,
    ) -> Result<Option<[f64; 2]>, Error> {
        if !action.uses_pointer() || !self.natural(page) {
            return Ok(None);
        }
        // The movement can make the page navigate, and the same selector could match
        // in the new document.
        let allowed = || {
            let state = self.state.lock().expect("Browser owner");
            state.resource(scope.reference, Some(Kind::Frame))?;
            drop(state);
            allowed()
        };
        if let Some(center) = self.center(scope, locator, !force, deadline).await {
            self.travel(page, center, deadline, &allowed).await?;
        }
        let end = match action {
            Action::Drag { target } => self.center(scope, target, false, deadline).await,
            _ => None,
        };
        if self.frame_current(&scope.wire, deadline).await? != scope.reference {
            return Err("DOCUMENT_CHANGED".into());
        }
        allowed()?;
        Ok(end)
    }

    /// The middle of an element in its page's viewport, if it can be measured.
    /// Scrolling waits for the element to hold still, which a forced action doesn't.
    async fn center(
        &self,
        scope: &Resource,
        locator: &Locator,
        scroll: bool,
        deadline: Instant,
    ) -> Option<[f64; 2]> {
        let element = self.element(scope, locator, deadline).await.ok()?;
        let measured = self.measure(&element, scroll, deadline).await;
        let _ = self.dispose_element(&element).await;
        let measured = measured.ok()?;
        let field = |name: &str| measured["value"][name].as_f64();
        let along = |start: &str, length: &str| Some(field(start)? + field(length)? / 2.0);
        let center = [along("x", "width")?, along("y", "height")?];
        center.iter().all(|value| *value >= 0.0).then_some(center)
    }

    async fn measure(
        &self,
        element: &ObjectRef,
        scroll: bool,
        deadline: Instant,
    ) -> Result<Value, Error> {
        let connection = self.connection()?;
        let params = json!({});
        if scroll {
            connection
                .retained(
                    element,
                    "scrollIntoViewIfNeeded",
                    params.clone(),
                    deadline,
                    false,
                )
                .await?;
        }
        let measured = connection
            .retained(element, "boundingBox", params, deadline, false)
            .await?;
        Ok(measured.unwrap_or_default())
    }
}
