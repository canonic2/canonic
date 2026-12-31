//! Browser discovery, input ownership and operation supervision.
use super::{Backend, Browsers, Outcome, Page, Refusal};
use uuid::Uuid;

/// Public actions on a browser connection outside the page request queue.
#[derive(Debug)]
pub enum Session {
    Status {
        details: bool,
        operation: Option<Uuid>,
        wait_ms: u32,
    },
    History {
        cursor: Option<String>,
        limit: u64,
    },
    Cancel {
        operation: Uuid,
    },
    ControlStatus,
    Acquire {
        version: u64,
        viewer: Option<(String, Page)>,
    },
    Release {
        version: u64,
    },
}

impl Session {
    /// # Errors
    /// Reject invalid bounds or a viewer for a different connection.
    pub fn validate(&self, connection: Option<Uuid>) -> Outcome<()> {
        match self {
            Session::Acquire { version: 0, .. }
            | Session::Release { version: 0 }
            | Session::History {
                limit: 0 | 101.., ..
            }
            | Session::Status {
                wait_ms: 30_001.., ..
            } => return Err(Refusal::new("INVALID_ARGUMENT")),
            Session::Acquire {
                viewer: Some((viewer, page)),
                ..
            } => {
                if let Some(id) = connection {
                    super::scoped(id, *page)?;
                }
                if viewer.trim().is_empty() {
                    return Err(Refusal::new("INVALID_ARGUMENT"));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Hosts can provide discovery and control without exposing their transport.
pub trait Management: Backend {
    fn inspect(
        &self,
        engine: Option<Self::Engine>,
        details: bool,
    ) -> impl Future<Output = Outcome<Self::Output>> + Send;
    fn manage(
        &self,
        pool: &str,
        connection: Uuid,
        command: Session,
    ) -> impl Future<Output = Outcome<Self::Output>> + Send;
}

impl<B: Management> Browsers<B> {
    /// # Errors
    /// Report unavailable engines or a failed probe without starting a session.
    pub async fn inspect(&self, engine: Option<B::Engine>, details: bool) -> Outcome<B::Output> {
        self.owners.inspect(engine, details).await
    }

    /// # Errors
    /// Refuse unknown connections, foreign viewers and stale control versions.
    pub async fn manage(&self, connection: Uuid, command: Session) -> Outcome<B::Output> {
        if !self.owns(connection) {
            return Err(Refusal::new("NO_BROWSER"));
        }
        command.validate(Some(connection))?;
        self.owners.manage(&self.pool, connection, command).await
    }
}
