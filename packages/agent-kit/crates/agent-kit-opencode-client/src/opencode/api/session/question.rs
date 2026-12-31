use super::{
    Decision, Error, Request, Requests, Response, Review, Session, Value, data, operation,
};
use crate::opencode::tools::question::{Form, State};

impl Session<'_> {
    /// Create only for an interactive recipient and after reviewing the
    /// question permission and all prompt text. A create receipt does not
    /// resume a pending model call.
    ///
    /// # Errors
    /// Refuses unavailable presentation, stale identity and changed questions.
    pub fn ask(
        &self,
        form: &Form,
        interactive: bool,
        approve: impl FnOnce(&Form) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        if !interactive || form.session() != self.id() || !approve(form) {
            return Err(Error::Parameters);
        }
        let info = Requests::Forms.create(self, form.body().clone(), send)?;
        if !form.matches(&info) {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Read the current decision after a notification, reconnect or
    /// uncertain write. The caller owns deduplication on resume.
    ///
    /// # Errors
    /// Rejects a different session or changed prompt.
    pub fn question(
        &self,
        form: &Form,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<State, Error> {
        if form.session() != self.id() {
            return Err(Error::Parameters);
        }
        let request = self.request("session.form.get", &[("formID", form.id())], vec![], None)?;
        let detail = data(send(operation(request, "GET")?)?)?;
        form.observe(&detail).map_err(|_| Error::Response)
    }

    /// Submit a complete answer or cancel on dismissal. The session client
    /// checks the latest detail immediately before the write.
    ///
    /// # Errors
    /// Rejects invalid choices, settled or stale forms and failed delivery.
    pub fn answer(
        &self,
        form: &Form,
        answer: Option<&Value>,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        if form.session() != self.id() {
            return Err(Error::Parameters);
        }
        let decision = if let Some(answer) = answer {
            form.answers(answer).map_err(|_| Error::Parameters)?;
            Decision::Answer(answer)
        } else {
            Decision::Cancel(None)
        };
        let pending = self.pending(Review::Form(form.id()), &mut send)?;
        if !form.matches(pending.detail()) {
            return Err(Error::Response);
        }
        pending.reply(decision, send)
    }
}
