//! Account-bound native SDK operations. The host chooses each request,
//! including credentials, optional parameters and the transport. Review
//! actual HTTP destinations independently. SDK outputs can contain
//! private media and URLs. Fetching those URLs is a separate operation.
use super::{Catalog, Connection, Error, Resolved, Revocation, Route, failure, sdk};
use sdk::{
    ApiKind,
    experimental::{ExtractionRequest, ExtractionResponse},
};
pub mod images;
mod jobs;
pub use jobs::{Action, Job, Output, Stage, Ticket};

/// A media stream can outlive its borrowed client, but a revoked client
/// or invalidated catalog prevents any more events from reaching callers.
pub struct Events<'a, S> {
    catalog: &'a Catalog<'a>,
    revocation: Revocation,
    inner: Option<S>,
}

impl Connection<'_> {
    fn admit<R>(
        &self,
        route: &Route<'_>,
        modality: &str,
        kind: ApiKind,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<R>,
        model: impl FnOnce(&R) -> &sdk::Model,
    ) -> Result<R, Error> {
        self.check_route(route)?;
        let resolved = self
            .catalog
            .select(&route.choice, modality, route.policies)
            .map_err(|_| Error::Unavailable)?;
        let request = authorize(&resolved).ok_or(Error::Declined)?;
        let model = model(&request);
        self.verify_api(model)?;
        let id: &str = model.id();
        if model.kind() != kind
            || model.provider() != route.native_provider
            || resolved.model["modelID"] != id
        {
            return Err(Error::Route);
        }
        Ok(request)
    }
}

macro_rules! unary {
    ($method:ident, $kind:ident, $name:literal, $request:ident, $response:ident, $call:ident $(, $namespace:ident)? $(=> $project:path)?) => {
        impl Connection<'_> {
            /// Execute the approved request and return the complete SDK
            /// response, preserving metadata and the original output order.
            ///
            /// # Errors
            /// Rejects unavailable, mismatched or declined selections.
            /// After dispatch, failures can follow a remote effect.
            pub async fn $method(
                &self,
                route: &Route<'_>,
                authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::$request>,
            ) -> Result<sdk::$response, Error> {
                let request = self.admit(route, $name, ApiKind::$kind, authorize, |r| &r.model)?;
                self.finish(self.client$(.$namespace())?.$call(request)).await $(.map($project))?
            }
        }
    };
}
unary!(
    embed,
    Embedding,
    "embedding",
    EmbeddingRequest,
    EmbeddingResponse,
    embed
);
unary!(
    decide,
    Decision,
    "decision",
    DecisionRequest,
    DecisionResponse,
    decide
);

impl Connection<'_> {
    /// Use the SDK's experimental extraction protocol for an explicitly
    /// advertised extraction model. The caller selects the field schema.
    ///
    /// # Errors
    /// Rejects a stale or wrong route, declined input and failed extraction.
    pub async fn extract(
        &self,
        route: &Route<'_>,
        authorize: impl FnOnce(&Resolved<'_>) -> Option<ExtractionRequest>,
    ) -> Result<ExtractionResponse, Error> {
        let request = self.admit(route, "extraction", ApiKind::Extraction, authorize, |r| {
            &r.model
        })?;
        self.finish(self.client.extract(request)).await
    }
}

macro_rules! streamed {
    ($method:ident,$open:ident,$kind:ident,$name:literal,$request:ident,$response:ident,$stream:ident,$event:ident $(=> $batch:path,$item:path)?) => {
        unary!(
            $method, $kind, $name, $request, $response, generate, $method $(=> $batch)?
        );
        impl<'a> Connection<'a> {
            /// Start a revocable stream using this account's SDK client.
            ///
            /// # Errors
            /// Rejects declined or invalid requests and failed stream setup.
            pub async fn $open(
                &self,
                route: &Route<'_>,
                authorize: impl FnOnce(&Resolved<'_>) -> Option<sdk::$request>,
            ) -> Result<Events<'a, sdk::$stream>, Error> {
                let request = self.admit(route, $name, ApiKind::$kind, authorize, |r| &r.model)?;
                let stream = self.finish(self.client.$method().stream(request)).await?;
                Ok(Events {
                    catalog: self.catalog,
                    revocation: self.revocation(),
                    inner: Some(stream),
                })
            }
        }

        impl Events<'_, sdk::$stream> {
            /// Receive the next authorized event. An error ends the stream.
            ///
            /// # Errors
            /// Reports provider failure, revocation or catalog retirement.
            pub async fn next(&mut self) -> Result<Option<sdk::$event>, Error> {
                let Some(inner) = &mut self.inner else {
                    return Ok(None);
                };
                let current = || self.catalog.snapshot().map_err(|_| Error::Unavailable);
                let result = async {
                    current()?;
                    let value = self.revocation.wait(inner.next()).await?;
                    current()?;
                    value.transpose().map_err(|e| failure(&e))
                }
                .await;
                if !matches!(result, Ok(Some(_))) {
                    self.inner = None;
                }
                result $(.map(|next|next.map($item)))?
            }
        }
    };
}

streamed!(
    image,
    stream_image,
    Image,
    "image",
    ImageRequest,
    ImageResponse,
    ImageEventStream,
    ImageEvent => images::response,images::event
);
streamed!(
    video,
    stream_video,
    Video,
    "video",
    VideoRequest,
    VideoResponse,
    VideoEventStream,
    VideoEvent
);
streamed!(
    speech,
    stream_speech,
    Speech,
    "speech",
    SpeechRequest,
    SpeechResponse,
    SpeechEventStream,
    SpeechEvent
);
streamed!(
    transcription,
    stream_transcription,
    Transcription,
    "transcription",
    TranscriptionRequest,
    TranscriptionResponse,
    TranscriptionEventStream,
    TranscriptionEvent
);
