//! Durable job identities. The caller authenticates saved tickets and
//! serializes all owners of the same remote job, including across restarts.
use super::{ApiKind, Connection, Error, Resolved, Route, sdk};
use crate::opencode::models::Binding;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Principal {
    Credential(String),
    Environment(String),
    Anonymous,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    scope: String,
    principal: Principal,
    alias: String,
    selection: String,
    variant: Option<String>,
    provider: String,
    model: String,
    api: String,
    kind: ApiKind,
}

/// Private metadata, including the provider's opaque job ID. No SDK
/// client, credential, prompt or media bytes are serialized.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    identity: Identity,
    id: String,
}

impl Ticket {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Unknown,
    Running,
    Completed,
    Failed,
    Cancelled,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Resume,
    Status,
    Cancel,
    Result,
}

pub enum Output {
    Image(Box<sdk::ImageResponse>),
    Video(Box<sdk::VideoResponse>),
    Transcription(Box<sdk::TranscriptionResponse>),
}

/// One admitted client and model. Drop this handle on account rotation.
pub struct Job<'a> {
    connection: &'a Connection<'a>,
    ticket: Ticket,
    model: sdk::Model,
    stage: Stage,
}

fn modality(kind: ApiKind) -> Result<&'static str, Error> {
    match kind {
        ApiKind::Image => Ok("image"),
        ApiKind::Video => Ok("video"),
        ApiKind::Transcription => Ok("transcription"),
        _ => Err(Error::Route),
    }
}

impl Identity {
    fn new(scope: &str, route: &Route<'_>, model: &sdk::Model) -> Result<Self, Error> {
        let api = model.api().name();
        if scope.trim().is_empty()
            || api.trim().is_empty()
            || model.provider() != route.native_provider
        {
            return Err(Error::Route);
        }
        let id: &str = model.id();
        let principal = match route.choice.binding {
            Binding::Anonymous => Principal::Anonymous,
            Binding::Credential(value) => Principal::Credential(value.into()),
            Binding::Environment(value) => Principal::Environment(value.into()),
        };
        Ok(Self {
            scope: scope.into(),
            principal,
            alias: route.choice.provider.into(),
            selection: route.choice.model.into(),
            variant: route.choice.variant.map(str::to_owned),
            provider: route.native_provider.into(),
            model: id.into(),
            api: api.into(),
            kind: model.kind(),
        })
    }
}

macro_rules! start {
    ($name:ident,$method:ident,$kind:ident,$request:ident) => {
        impl Connection<'_> {
            /// Start a new remote job. Bind the scope to the current
            /// authenticated account, endpoint and project. Persist the
            /// ticket before polling. Never resubmit after a lost receipt.
            ///
            /// # Errors
            /// Rejects stale or unapproved requests and ambiguous delivery.
            pub async fn $name(
                &self,
                scope: &str,
                route: &Route<'_>,
                authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::$request>,
            ) -> Result<Job<'_>, Error> {
                let kind = ApiKind::$kind;
                let request = self.admit(route, modality(kind)?, kind, authorize, |r| &r.model)?;
                let model = request.model.clone();
                let identity = Identity::new(scope, route, &model)?;
                let receipt = self.finish(self.client.$method().start(request)).await?;
                if receipt.id.trim().is_empty() {
                    return Err(Error::Provider { retryable: false });
                }
                Ok(Job {
                    connection: self,
                    ticket: Ticket {
                        identity,
                        id: receipt.id,
                    },
                    model,
                    stage: Stage::Unknown,
                })
            }
        }
    };
}

start!(start_image, image, Image, ImageRequest);
start!(start_video, video, Video, VideoRequest);
start!(
    start_transcription,
    transcription,
    Transcription,
    TranscriptionRequest
);

impl Connection<'_> {
    /// Reopen an authenticated ticket without starting a new job. Supply
    /// the scope from the current host binding independently of the ticket.
    /// A status observation is required before retrieval or cancellation.
    ///
    /// # Errors
    /// Refuses a different account, scope, model, variant, provider or API.
    pub fn resume_job(
        &self,
        scope: &str,
        route: &Route<'_>,
        ticket: Ticket,
        model: sdk::Model,
        approve: impl FnOnce(Action, &Ticket, &Resolved<'_>) -> bool,
    ) -> Result<Job<'_>, Error> {
        if ticket.id.trim().is_empty() || ticket.identity != Identity::new(scope, route, &model)? {
            return Err(Error::Route);
        }
        self.verify_api(&model)?;
        let job = Job {
            connection: self,
            ticket,
            model,
            stage: Stage::Unknown,
        };
        job.check(route, Action::Resume, approve)?;
        Ok(job)
    }
}

impl Job<'_> {
    #[must_use]
    pub fn ticket(&self) -> &Ticket {
        &self.ticket
    }

    #[must_use]
    pub fn stage(&self) -> Stage {
        self.stage
    }

    fn check(
        &self,
        route: &Route<'_>,
        action: Action,
        approve: impl FnOnce(Action, &Ticket, &Resolved<'_>) -> bool,
    ) -> Result<(), Error> {
        let identity = &self.ticket.identity;
        if route.choice.model != identity.selection
            || route.choice.variant != identity.variant.as_deref()
        {
            return Err(Error::Route);
        }
        self.connection.admit(
            route,
            modality(identity.kind)?,
            identity.kind,
            |selection| approve(action, &self.ticket, selection).then(|| self.model.clone()),
            |model| model,
        )?;
        Ok(())
    }

    /// Poll once. Failed responses cannot grant cancellation or retrieval.
    ///
    /// # Errors
    /// Fails on stale identity, refusal or a lost response.
    pub async fn status(
        &mut self,
        route: &Route<'_>,
        approve: impl FnOnce(Action, &Ticket, &Resolved<'_>) -> bool,
    ) -> Result<sdk::JobStatus, Error> {
        if !matches!(self.stage, Stage::Unknown | Stage::Running) {
            return Err(Error::Route);
        }
        self.check(route, Action::Status, approve)?;
        self.stage = Stage::Unknown;
        let client = &self.connection.client;
        let id = self.ticket.id();
        let result = match self.model.kind() {
            ApiKind::Image => {
                self.connection
                    .finish(client.image().status(&self.model, id))
                    .await?
            }
            ApiKind::Video => {
                self.connection
                    .finish(client.video().status(&self.model, id))
                    .await?
            }
            ApiKind::Transcription => {
                self.connection
                    .finish(client.transcription().status(&self.model, id))
                    .await?
            }
            _ => return Err(Error::Route),
        };
        self.stage = match &result {
            sdk::JobStatus::Running { .. } => Stage::Running,
            sdk::JobStatus::Completed => Stage::Completed,
            sdk::JobStatus::Failed { .. } => Stage::Failed,
            sdk::JobStatus::Cancelled => Stage::Cancelled,
            sdk::JobStatus::Expired => Stage::Expired,
            _ => return Err(Error::Provider { retryable: false }),
        };
        Ok(result)
    }

    /// Reconcile a lost reply with a new status read before another write.
    ///
    /// # Errors
    /// Fails without a running observation or on refused or failed delivery.
    pub async fn cancel(
        &mut self,
        route: &Route<'_>,
        approve: impl FnOnce(Action, &Ticket, &Resolved<'_>) -> bool,
    ) -> Result<(), Error> {
        if self.stage != Stage::Running {
            return Err(Error::Route);
        }
        self.check(route, Action::Cancel, approve)?;
        self.stage = Stage::Unknown;
        let client = &self.connection.client;
        let id = self.ticket.id();
        match self.model.kind() {
            ApiKind::Image => {
                self.connection
                    .finish(client.image().cancel(&self.model, id))
                    .await?;
            }
            ApiKind::Video => {
                self.connection
                    .finish(client.video().cancel(&self.model, id))
                    .await?;
            }
            ApiKind::Transcription => {
                self.connection
                    .finish(client.transcription().cancel(&self.model, id))
                    .await?;
            }
            _ => return Err(Error::Route),
        }
        self.stage = Stage::Cancelled;
        Ok(())
    }

    /// Retrieve an observed completed job with independent authorization.
    ///
    /// # Errors
    /// Fails before completion, on retirement or when retrieval fails.
    pub async fn result(
        &mut self,
        route: &Route<'_>,
        approve: impl FnOnce(Action, &Ticket, &Resolved<'_>) -> bool,
    ) -> Result<Output, Error> {
        if self.stage != Stage::Completed {
            return Err(Error::Route);
        }
        self.check(route, Action::Result, approve)?;
        let client = &self.connection.client;
        let id = self.ticket.id();
        Ok(match self.model.kind() {
            ApiKind::Image => Output::Image(Box::new(
                self.connection
                    .finish(client.image().result(&self.model, id))
                    .await?,
            )),
            ApiKind::Video => Output::Video(Box::new(
                self.connection
                    .finish(client.video().result(&self.model, id))
                    .await?,
            )),
            ApiKind::Transcription => Output::Transcription(Box::new(
                self.connection
                    .finish(client.transcription().result(&self.model, id))
                    .await?,
            )),
            _ => return Err(Error::Route),
        })
    }
}
