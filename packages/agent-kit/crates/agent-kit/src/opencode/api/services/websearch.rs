use super::{Error, Request, Response, Search};
use crate::opencode::{
    policy::Policies,
    tools::websearch::{Attempt, Call, Failure, Pool},
};
use serde_json::Value;

fn index(count: usize) -> Result<usize, Failure> {
    if count == 0 {
        return Err(Failure::Unavailable);
    }
    let upper = usize::MAX - usize::MAX % count;
    loop {
        let mut bytes = [0; std::mem::size_of::<usize>()];
        getrandom::fill(&mut bytes).map_err(|_| Failure::Unavailable)?;
        let value = usize::from_ne_bytes(bytes);
        if value < upper {
            return Ok(value % count);
        }
    }
}

impl Search<'_> {
    /// Run a tool query against this location's visible integrations. The
    /// transport reports an explicit provider failure for retryable responses.
    /// Never treat an ambiguous transport failure as permission to send the
    /// query elsewhere. Recheck authority inside the transport at dispatch.
    ///
    /// # Errors
    /// Stops on invalid scope, cancellation, uncertain delivery, denial,
    /// invalid results or exhaustion of the permitted providers.
    pub fn execute(
        &self,
        pool: &mut Pool,
        call: Call<'_>,
        policies: &Policies,
        mut approve: impl FnMut(Attempt<'_>) -> bool,
        mut send: impl FnMut(Request) -> Result<Response, Failure>,
    ) -> Result<Value, Failure> {
        self.location.check().map_err(|_| Failure::Unavailable)?;
        let ids = self
            .visible(policies)
            .filter_map(|v| v["id"].as_str())
            .collect::<Vec<_>>();
        pool.run(
            call,
            &ids,
            index,
            std::time::Instant::now,
            |attempt| self.location.check().is_ok() && approve(attempt),
            |attempt| {
                let mut failure = Failure::Invalid;
                self.query(
                    attempt.provider,
                    attempt.query.text(),
                    policies,
                    |request| match send(request) {
                        Ok(response) if response.status == 429 => {
                            failure = Failure::RateLimit(None);
                            Err(Error::Response)
                        }
                        Ok(response) => Ok(response),
                        Err(issue) => {
                            failure = issue;
                            Err(Error::Response)
                        }
                    },
                )
                .map_err(|_| failure)
            },
        )
    }
}
