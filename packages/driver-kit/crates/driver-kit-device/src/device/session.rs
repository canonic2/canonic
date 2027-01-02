//! Semantic operations on an authorized device and application.
use super::{
    Action, Prepared, Refusal, Replacement, Screen, center, describe_matches, edit_query,
    read_value, satisfies, scroll_swipe, swipe_points,
};
use canonic_driver_kit_core::element::{Direction, MobileElement, State};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Native adapters own platform setup, file authorization and wire encoding.
pub trait Backend: Send + Sync {
    /// Read the current accessibility tree and its display bounds.
    fn observe(
        &self,
        target: &str,
        app: &str,
    ) -> impl Future<Output = Result<Screen, Refusal>> + Send;
    /// Capture the selected display without publishing an artifact.
    fn screenshot(&self, target: &str) -> impl Future<Output = Result<Vec<u8>, Refusal>> + Send;
    /// Report how this target can replace text before focusing a field.
    fn replacement(&self, target: &str) -> Replacement;
    /// Check platform support and authority without sending input.
    ///
    /// # Errors
    /// Refuse unsupported or unauthorized actions before any step in a sequence runs.
    fn validate(&self, target: &str, action: &Action) -> Result<(), Refusal>;
    /// Dispatch once. Mark a refusal uncertain if the action may have reached the device.
    fn perform(
        &self,
        target: &str,
        action: Action,
    ) -> impl Future<Output = Result<(), Refusal>> + Send;
}

/// Pause between two looks at the screen.
const POLL_PAUSE: Duration = Duration::from_millis(250);

/// Borrow a connection. The caller owns its lifetime and selects the application.
pub struct Session<'a, B: Backend> {
    client: &'a B,
    target: &'a str,
    app: &'a str,
}

impl<'a, B: Backend> Session<'a, B> {
    #[must_use]
    pub fn new(client: &'a B, target: &'a str, app: &'a str) -> Self {
        Self {
            client,
            target,
            app,
        }
    }

    /// Validate and send one action.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn act(&self, action: Action) -> Result<(), Refusal> {
        self.preflight(&action)?;
        self.client.perform(self.target, action).await
    }

    fn preflight(&self, action: &Action) -> Result<(), Refusal> {
        action.validate()?;
        self.client.validate(self.target, action)
    }

    /// Observe the selected application.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn look(&self) -> Result<Screen, Refusal> {
        self.client.observe(self.target, self.app).await
    }

    /// Capture the display.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn screenshot(&self) -> Result<Vec<u8>, Refusal> {
        self.client.screenshot(self.target).await
    }
    /// Validate all actions before performing any.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn sequence(&self, actions: Vec<Action>) -> Result<(), Refusal> {
        let target = self.target;
        let failed = |index: usize, mut error: Refusal| {
            error.message = format!("action {} failed: {}", index + 1, error.message);
            error
        };
        for (index, action) in actions.iter().enumerate() {
            self.preflight(action).map_err(|e| failed(index, e))?;
        }
        for (index, action) in actions.into_iter().enumerate() {
            self.client.perform(target, action).await.map_err(|mut e| {
                e.uncertain |= index != 0;
                failed(index, e)
            })?;
        }
        Ok(())
    }

    async fn look_before(&self, deadline: Instant) -> Result<Screen, Refusal> {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = || Refusal::new("CONDITION_TIMEOUT", "observation timed out");
        if left.is_zero() {
            return Err(timeout());
        }
        tokio::time::timeout(left, self.look())
            .await
            .map_err(|_| timeout())?
    }

    /// Poll until the requested state holds or the deadline passes. A false result reports the last observation.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn wait_for(
        &self,
        element: &MobileElement,
        state: &State,
        deadline: Instant,
    ) -> Result<(Vec<Value>, bool), Refusal> {
        let (nodes, met, _) = self.poll(element, state, deadline).await?;
        Ok((nodes, met))
    }

    async fn poll(
        &self,
        element: &MobileElement,
        state: &State,
        deadline: Instant,
    ) -> Result<(Vec<Value>, bool, Screen), Refusal> {
        let prepared = Prepared::new(element)?;
        let mut previous = None;
        loop {
            let screen = match self.look_before(deadline).await {
                Ok(screen) => screen,
                Err(e) if e.code == "CONDITION_TIMEOUT" => return previous.unwrap_or(Err(e)),
                Err(e) => return Err(e),
            };
            let judged = prepared.find(&screen).and_then(|nodes| {
                let met = satisfies(state, &nodes, screen.complete)?;
                Ok((nodes, met, screen))
            });
            match &judged {
                Ok((_, true, _)) => return judged,
                Err(e) if e.code != "INCONCLUSIVE" => return judged,
                _ if Instant::now() + POLL_PAUSE >= deadline => return judged,
                _ => previous = Some(judged),
            }
            tokio::time::sleep(POLL_PAUSE).await;
        }
    }

    async fn one(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<(Value, Screen), Refusal> {
        let (mut nodes, met, screen) = self.poll(element, &State::Visible, deadline).await?;
        if !met {
            if nodes.is_empty() {
                return Err(Refusal::new(
                    "ELEMENT_NOT_FOUND",
                    "no visible match in the observed scope",
                ));
            }
            return Err(ambiguous(&nodes));
        }
        Ok((nodes.remove(0), screen))
    }

    /// Read one visible, unprotected field.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn read(
        &self,
        element: &MobileElement,
        deadline: Instant,
    ) -> Result<String, Refusal> {
        let (node, _) = self.one(element, deadline).await?;
        read_value(&node).map(str::to_owned)
    }

    /// Tap the center of one visible match.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn tap(&self, element: &MobileElement, deadline: Instant) -> Result<(), Refusal> {
        let (node, _) = self.one(element, deadline).await?;
        self.act(Action::Tap(center(&node)?)).await
    }

    /// Validate replacement before focusing the editable control.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn fill(
        &self,
        element: &MobileElement,
        text: String,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        let target = self.target;
        let mode = self.client.replacement(target);
        if mode == Replacement::Unsupported {
            return Err(Refusal::new(
                "CAPABILITY_UNAVAILABLE",
                "this target cannot replace text",
            ));
        }
        let (node, screen) = self.one(element, deadline).await?;
        let query = if mode == Replacement::FreshQuery {
            if !matches!(
                crate::ui::canonical_role(node["role"].as_str().unwrap_or_default()),
                "text_field" | "secure_text_field" | "text_area"
            ) || node["states"]["enabled"] != true
            {
                return Err(Refusal::new(
                    "FOCUS_NOT_PROVEN",
                    "replacement needs an enabled editable field",
                ));
            }
            Some(edit_query(&screen, &node)?)
        } else {
            None
        };
        let edit = Action::Text {
            text,
            replace: true,
            query,
        };
        self.preflight(&edit)?;
        if Instant::now() >= deadline {
            return Err(Refusal::new(
                "CONDITION_TIMEOUT",
                "the field lookup deadline expired before focus",
            ));
        }
        self.act(Action::Tap(center(&node)?)).await?;
        self.client
            .perform(target, edit)
            .await
            .map_err(|mut error| {
                error.uncertain = true;
                error
            })
    }

    /// Swipe across the center of the display.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn swipe(&self, direction: Direction) -> Result<(), Refusal> {
        let (from, to) = swipe_points(direction);
        self.act(Action::Swipe {
            from,
            to,
            duration_ms: 300,
            natural: false,
        })
        .await
    }

    /// Scroll until a single match is visible.
    ///
    /// # Errors
    /// Returns a refusal if validation, observation or platform execution fails.
    pub async fn scroll_to(
        &self,
        element: &MobileElement,
        direction: Direction,
        limit: usize,
        deadline: Instant,
    ) -> Result<(), Refusal> {
        let prepared = Prepared::new(element)?;
        let mut swipes = 0;
        while Instant::now() < deadline {
            let screen = self.look_before(deadline).await?;
            let nodes = match prepared.find(&screen) {
                Ok(nodes) => nodes,
                Err(e) if e.code == "INCONCLUSIVE" && Instant::now() + POLL_PAUSE < deadline => {
                    tokio::time::sleep(POLL_PAUSE).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            match nodes.len() {
                1 => return Ok(()),
                0 if swipes < limit && Instant::now() < deadline => {
                    self.swipe(scroll_swipe(direction)).await?;
                    swipes += 1;
                }
                0 => break,
                _ => return Err(ambiguous(&nodes)),
            }
        }
        Err(Refusal::new(
            "ELEMENT_NOT_FOUND",
            format!("no visible match after {swipes} swipes"),
        ))
    }
}

fn ambiguous(nodes: &[Value]) -> Refusal {
    Refusal::new("AMBIGUOUS_ELEMENT", describe_matches(nodes))
}
