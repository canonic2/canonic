//! Open a browser that is signed in with one of the workflow's logins.
use super::{Engine, Runner, Step0};
use crate::drivers::sign_in;
use crate::logins::explain;
use serde_json::json;
use std::time::Instant;

impl Runner<'_> {
    /// Sign in on a page that no step can reach, and leave a blank page called
    /// `name` with the signed-in session.
    pub(super) async fn sign_in(
        &mut self,
        line: usize,
        login: &str,
        engine: Engine,
        name: &str,
    ) -> Step0 {
        let goal = self.goal;
        let end = Instant::now() + self.browser_timeout();
        // Once the password is read, a result that holds it fails its step.
        let mask = goal.mask.clone();
        let withhold = move |password: &str| mask.add(password);
        let (saved, request) = goal
            .logins
            .as_ref()
            .and_then(|logins| logins.request(login, end, withhold))
            .ok_or_else(|| self.failure(line, format!("The login `{login}` is unavailable")))?;
        self.evidence.programs.push(json!({
            "line":line,"kind":"browser","engine":engine,"url":saved.origin(),"login":login,
        }));
        let directory = self.claim_page(line, name).await?;
        sign_in::enter(&mut self.browsers, name, request, engine, &directory, end)
            .await
            .map_err(|refusal| {
                let reason = explain(&refusal.code, login, saved);
                self.failure(line, format!("Cannot sign in with `{login}`. {reason}"))
            })
    }
}
