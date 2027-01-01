//! Trusted sign-in and sign-in detection through the owned native pages.
use super::*;
use crate::browser::authentication::{self, Pages};

/// Journey steps run as this operation's own page work.
struct WorkerPages<'a> {
    worker: &'a mut Worker,
    id: Uuid,
}
impl Pages for WorkerPages<'_> {
    fn main_document(
        &mut self,
        page: Reference,
        deadline: Instant,
    ) -> authentication::DocumentRead<'_> {
        Box::pin(async move {
            let worker = &mut *self.worker;
            let route = worker
                .index
                .route(page, Some(Kind::Page))
                .map_err(resource_error)?;
            let tree = worker
                .call_read(
                    self.id,
                    Some(&route.session_id),
                    "Page.getFrameTree",
                    json!({}),
                    deadline,
                )
                .await?;
            let committed = &tree["frameTree"]["frame"];
            let frame = worker
                .index
                .page_frame(page, None)
                .map_err(resource_error)?;
            let native = worker
                .index
                .native(frame, Kind::Frame)
                .map_err(resource_error)?;
            let loader = worker
                .index
                .loader(frame)
                .map_err(resource_error)?
                .ok_or("DOCUMENT_UNAVAILABLE")?;
            if committed["id"] != native || committed["loaderId"] != loader || loader.is_empty() {
                return Err("DOCUMENT_CHANGED".into());
            }
            let origin = committed["url"]
                .as_str()
                .and_then(authentication::committed_origin)
                .filter(|origin| committed["securityOrigin"].as_str() == Some(origin.as_str()))
                .ok_or("DOCUMENT_UNAVAILABLE")?;
            Ok((origin, frame))
        })
    }
    fn run(
        &mut self,
        request: Request,
        deadline: Instant,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, Error>> + Send + '_>> {
        Box::pin(self.worker.execute_one(self.id, request, deadline))
    }
    fn secret_policy(&mut self, page: Reference) -> Result<(), Error> {
        let context = self.context(page)?;
        let reason = if self.worker.trace.is_some() {
            Some("trace")
        } else if self.worker.har_archives.capturing(context) {
            Some("har_capture")
        } else {
            (self.worker.routing_rules.manual(page) || self.worker.routing_rules.manual(context))
                .then_some("request_callbacks")
        };
        authentication::secret_policy(page, reason)
    }
    fn withhold_request_bodies(&mut self, page: Reference) -> Result<Reference, Error> {
        let context = self.context(page)?;
        self.worker
            .diagnostics
            .history
            .withhold_bodies(context, true);
        Ok(context)
    }
    fn release_request_bodies(
        &mut self,
        context: Reference,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        // Requests the browser reported during entry are recorded first.
        let _ = self.worker.drain();
        self.worker
            .diagnostics
            .history
            .withhold_bodies(context, false);
        Box::pin(async {})
    }
}
impl WorkerPages<'_> {
    fn context(&self, page: Reference) -> Result<Reference, Error> {
        Ok(self
            .worker
            .index
            .list(Kind::Page)
            .into_iter()
            .find_map(|(candidate, context)| (candidate == page).then_some(context))
            .flatten()
            .ok_or("STALE_REFERENCE")?)
    }
}

impl Worker {
    /// `auth_*` requests as this operation's own page work.
    pub(super) async fn execute_authentication(
        &mut self,
        id: Uuid,
        request: Request,
        deadline: Instant,
    ) -> Result<Value, Error> {
        authentication::execute(&mut WorkerPages { worker: self, id }, request, deadline).await
    }
}
