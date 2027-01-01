//! Optional model connections. An application chooses one trusted account and
//! supplies its own admission policy, network transport and client tool loop.
mod claude;
mod connection;
mod conversations;
mod direct;
pub mod inference;
pub use inference::proxy;
pub mod messages;
mod models;
mod process;
pub mod sse;

pub use claude::{
    ClaudeCode, ClaudeDecoder, ClaudeOptions, ClaudeRequest, Event, IsolatedConversation,
    PendingProfile, ProfileError, SystemPrompt, Turn,
};
pub use connection::{Auth, Connection, Endpoint};
pub use conversations::{Conversation, Conversations, Lease, OpenError, Selection};
pub use direct::Direct;
pub use models::ModelList;
pub use process::{Captured, Exchange, InputMode, Limits, NativeProcess, Wait};

/// Errors contain no prompt, credential, provider diagnostic or child output.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid provider, model or account configuration")]
    Configuration,
    #[error("sign in to a Claude subscription with claude auth login")]
    Login,
    #[error("cannot run native agent")]
    Process,
    #[error("provider did not return a valid result")]
    Response,
    /// Repeating the same request on this account won't help.
    #[error("provider refused the request")]
    Refused,
    #[error("provider deadline expired")]
    Timeout,
    #[error("provider output too large")]
    Limit,
    #[error("unsupported message or tool selection")]
    Request,
}

fn random_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Process)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}
