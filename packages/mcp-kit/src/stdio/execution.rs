//! Admission-time ownership for the opt-in process adapter. Ordinary drivers
//! retain the zero-allocation in-process path.
use super::{Context, Handler, Options, Outcome, Request, ServeError};
use crate::Catalog;

#[derive(Clone, Default)]
pub(crate) struct Binding {
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    reservation: Option<std::sync::Arc<crate::worker::Reservation>>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    generation: Option<std::sync::Arc<crate::worker::generations::Reservation>>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    remote: bool,
}
impl Binding {
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) fn remote() -> Self {
        Self {
            remote: true,
            reservation: None,
            generation: None,
        }
    }
    pub(crate) fn retain(&self, outcome: Outcome) -> Outcome {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if self.reservation.is_some() || self.generation.is_some() {
            return match outcome {
                Outcome::Confirm(confirm) => {
                    let retained = Retained {
                        callback: confirm.resume,
                        binding: self.clone(),
                    };
                    Outcome::Confirm(super::Confirm::new(
                        confirm.message,
                        move |decision, context| retained.confirm(decision, context),
                    ))
                }
                Outcome::Elicit(step) => {
                    let retained = Retained {
                        callback: step.resume,
                        binding: self.clone(),
                    };
                    Outcome::Elicit(super::Elicit {
                        question: step.question,
                        resume: Box::new(move |answer, context| retained.elicit(answer, context)),
                        source_closed: step.source_closed,
                    })
                }
                outcome => outcome,
            };
        }
        outcome
    }
    pub(crate) fn call(
        &self,
        handler: &impl Handler,
        request: Request,
        context: &Context,
    ) -> Outcome {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(reservation) = &self.reservation {
            return reservation.call(request, context);
        }
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(generation) = &self.generation {
            return generation.call(request, context);
        }
        handler.call(request, context)
    }
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) fn hold(&self) -> Result<Option<crate::worker::Hold>, crate::worker::Error> {
        if self.remote || self.generation.is_some() {
            // A remote process cannot create a frontend reservation locally.
            // Consumers need an explicit resource protocol before resources escape.
            return Err(crate::worker::Error::Contract);
        }
        self.reservation
            .as_ref()
            .map(|reservation| reservation.hold())
            .transpose()
    }
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) fn origin(
        &self,
    ) -> Result<Option<crate::worker::generations::Origin>, crate::worker::Error> {
        if self.remote || self.reservation.is_some() {
            return Err(crate::worker::Error::Contract);
        }
        self.generation
            .as_ref()
            .map(|reservation| reservation.hold())
            .transpose()
    }
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    fn resume(&self, callback: impl FnOnce() -> Outcome) -> Outcome {
        if let Some(reservation) = &self.reservation {
            return reservation.resume(callback);
        }
        if let Some(generation) = &self.generation {
            return generation.resume(callback);
        }
        callback()
    }
}

// Drop the proxy callback before releasing the original process reservation.
// The scheduler's Meta may be dropped first on cancellation/EOF/late outcomes.
#[cfg(all(feature = "worker-process", any(unix, windows)))]
struct Retained<F> {
    callback: F,
    binding: Binding,
}
#[cfg(all(feature = "worker-process", any(unix, windows)))]
impl Retained<super::Resume> {
    fn confirm(self, decision: crate::Decision, context: &Context) -> Outcome {
        let Self { callback, binding } = self;
        let outcome = binding.resume(|| callback(decision, context));
        drop(binding);
        outcome
    }
}
#[cfg(all(feature = "worker-process", any(unix, windows)))]
impl Retained<super::ElicitResume> {
    fn elicit(self, answer: crate::elicitation::Answer, context: &Context) -> Outcome {
        let Self { callback, binding } = self;
        let outcome = binding.resume(|| callback(answer, context));
        drop(binding);
        outcome
    }
}

pub(crate) struct Execution {
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    frontend: Option<std::sync::Arc<crate::worker::Frontend>>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    _attachment: Option<crate::worker::Attachment>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    generations: Option<std::sync::Arc<crate::worker::generations::Frontend>>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    _generation_attachment: Option<crate::worker::generations::Attachment>,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    cleanup: std::time::Duration,
}
impl Execution {
    pub(crate) fn new(
        options: &Options,
        catalog: Option<&Catalog>,
        dispatcher: &super::Wakeup,
    ) -> Result<Self, ServeError> {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        {
            if options.worker.is_some() && options.generations.is_some() {
                return Err(ServeError::Options("select one process lifecycle mode"));
            }
            let generation_attachment = options
                .generations
                .as_ref()
                .map(|frontend| {
                    frontend
                        .attach(
                            catalog.ok_or(ServeError::Options("missing application catalog"))?,
                            options,
                        )
                        .map_err(ServeError::Worker)
                })
                .transpose()?;
            let attachment = options
                .worker
                .as_ref()
                .map(|frontend| {
                    frontend
                        .attach(
                            catalog.ok_or(ServeError::Options("missing process worker catalog"))?,
                            options,
                            dispatcher,
                        )
                        .map_err(ServeError::Worker)
                })
                .transpose()?;
            Ok(Self {
                frontend: options.worker.clone(),
                _attachment: attachment,
                generations: options.generations.clone(),
                _generation_attachment: generation_attachment,
                cleanup: options.disconnect_grace,
            })
        }
        #[cfg(not(all(feature = "worker-process", any(unix, windows))))]
        {
            let _ = (options, catalog, dispatcher);
            Ok(Self {})
        }
    }
    pub(crate) fn reserve(
        &self,
        request: &Request,
        context: Option<&crate::RequestContext>,
    ) -> Result<Binding, &'static str> {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.generations {
            if matches!(request, Request::Resource(_)) {
                return Ok(Binding::default());
            }
            let generation = frontend.reserve(request, context).map_err(
                |_| "Application generation could not admit the request; inspect generation status",
            )?;
            return Ok(Binding {
                reservation: None,
                generation: Some(generation),
                remote: false,
            });
        }
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.frontend {
            if matches!(request, Request::Resource(_)) {
                return Ok(Binding::default());
            }
            let reservation = frontend
                .reserve(request)
                .map_err(|error| match error {
                    crate::worker::Error::Busy
                    | crate::worker::Error::Process(canonic_supervisor_kit::Error::Capacity) =>
                        "Server request capacity reached",
                    crate::worker::Error::Process(canonic_supervisor_kit::Error::Draining) =>
                        "Worker admission is paused or closed",
                    crate::worker::Error::Contract => "Cannot encode process assignment",
                    crate::worker::Error::Process(_) => "Worker generation is unavailable; reconcile cleanup, then replace the worker or restart the frontend",
                })?;
            return Ok(Binding {
                reservation: Some(reservation),
                generation: None,
                remote: false,
            });
        }
        let _ = (request, context);
        Ok(Binding::default())
    }
    pub(crate) fn close(&self) {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.generations {
            frontend.close();
        }
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.frontend {
            frontend.close();
        }
    }
    pub(crate) fn publish_next(
        &self,
        receiver: &super::ChangeReceiver,
        session: &mut crate::Session,
    ) -> Option<Result<Vec<serde_json::Value>, crate::ConfigurationError>> {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.generations {
            return frontend.publish_next(receiver, session);
        }
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.frontend {
            return frontend.publish_next(receiver, session);
        }
        receiver
            .try_recv()
            .ok()
            .map(|pending| session.publish(pending.change))
    }
    pub(crate) fn finish(&self) -> Result<(), ServeError> {
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.generations {
            frontend.finish(std::time::Instant::now() + self.cleanup)?;
        }
        #[cfg(all(feature = "worker-process", any(unix, windows)))]
        if let Some(frontend) = &self.frontend {
            frontend.finish()?;
        }
        Ok(())
    }
}
