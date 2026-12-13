//! A bounded, connection-owned producer queue that wakes the dispatcher.
use super::Wakeup;
use crate::Change;
use std::sync::mpsc;

/// Changes buffered for one connection before publication must apply backpressure.
pub const CHANGE_BUFFER: usize = 16;

/// A nonblocking producer for the connection supplied to `Handler::connected`.
#[derive(Debug, Clone)]
pub struct ChangeSender {
    sender: mpsc::SyncSender<PendingChange>,
    dispatcher: Wakeup,
    prompts: bool,
    resources: bool,
}

pub(crate) struct PendingChange {
    pub(crate) change: Change,
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) _pin: Option<std::sync::Arc<crate::worker::Hold>>,
}
pub(crate) type ChangeReceiver = mpsc::Receiver<PendingChange>;

/// Publication refused before enqueueing. Each variant retains the unsent change.
#[derive(Debug, thiserror::Error)]
pub enum SendChangeError {
    /// The producer must retain/coalesce the change or report backpressure.
    #[error("subscription change queue is full")]
    Full(Change),
    /// This connection has ended; do not retry against this sender.
    #[error("subscription connection is closed")]
    Closed(Change),
    /// The change targets a disabled catalog or has an invalid resource URI.
    #[error("subscription change targets a disabled catalog or has an invalid resource URI")]
    Invalid(Change),
}

impl ChangeSender {
    /// Enqueues a change, without waiting for a worker or claiming wire delivery.
    ///
    /// # Errors
    /// Returns the unsent change for a disabled catalog, invalid URI, full queue
    /// or closed connection.
    pub fn send(&self, change: Change) -> Result<(), SendChangeError> {
        self.enqueue(PendingChange {
            change,
            #[cfg(all(feature = "worker-process", any(unix, windows)))]
            _pin: None,
        })
    }

    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) fn send_pinned(
        &self,
        change: Change,
        pin: std::sync::Arc<crate::worker::Hold>,
    ) -> Result<(), SendChangeError> {
        self.enqueue(PendingChange {
            change,
            _pin: Some(pin),
        })
    }

    fn enqueue(&self, pending: PendingChange) -> Result<(), SendChangeError> {
        let invalid = match &pending.change {
            Change::Tools(_) => false,
            Change::Prompts(_) => !self.prompts,
            Change::Resources(_) => !self.resources,
            Change::ResourceUpdated(uri) => {
                !self.resources || crate::resource::validate_uri(uri).is_err()
            }
        };
        if invalid {
            return Err(SendChangeError::Invalid(pending.change));
        }
        self.sender.try_send(pending).map_err(|error| match error {
            mpsc::TrySendError::Full(pending) => SendChangeError::Full(pending.change),
            mpsc::TrySendError::Disconnected(pending) => SendChangeError::Closed(pending.change),
        })?;
        self.dispatcher.wake();
        Ok(())
    }
}

pub(crate) fn channel(
    options: &crate::SessionOptions,
    dispatcher: Wakeup,
) -> (ChangeSender, ChangeReceiver) {
    let (sender, receiver) = mpsc::sync_channel(CHANGE_BUFFER);
    (
        ChangeSender {
            sender,
            dispatcher,
            prompts: options.prompts.is_some(),
            resources: options.resources.is_some()
                || options.skills.is_some()
                || options.apps.is_some(),
        },
        receiver,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn subscriptions_queue_is_bounded_and_returns_unsent_changes() {
        let (sender, receiver) = channel(&crate::SessionOptions::default(), Wakeup::current());
        let catalog = Arc::new(crate::Catalog::new(vec![]).unwrap());
        for _ in 0..CHANGE_BUFFER {
            sender.send(Change::Tools(catalog.clone())).unwrap();
        }
        let Err(SendChangeError::Full(Change::Tools(unsent))) =
            sender.send(Change::Tools(catalog.clone()))
        else {
            panic!("full queue")
        };
        assert!(Arc::ptr_eq(&catalog, &unsent));
        receiver.try_recv().unwrap();
        sender.send(Change::Tools(unsent)).unwrap();
        drop(receiver);
        assert!(matches!(
            sender.send(Change::Tools(catalog)),
            Err(SendChangeError::Closed(_))
        ));
        assert!(matches!(
            sender.send(Change::ResourceUpdated("relative".into())),
            Err(SendChangeError::Invalid(_))
        ));
    }

    #[test]
    fn subscriptions_sender_rejects_disabled_catalogs_before_queueing() {
        let (sender, receiver) = channel(&crate::SessionOptions::default(), Wakeup::current());
        let prompts = Arc::new(crate::PromptCatalog::new(vec![]).unwrap());
        let resources = Arc::new(crate::ResourceCatalog::new(vec![], vec![]).unwrap());
        let Err(SendChangeError::Invalid(Change::Prompts(unsent))) =
            sender.send(Change::Prompts(prompts.clone()))
        else {
            panic!("disabled prompts")
        };
        assert!(Arc::ptr_eq(&prompts, &unsent));
        assert!(matches!(
            sender.send(Change::Resources(resources.clone())),
            Err(SendChangeError::Invalid(_))
        ));
        assert!(matches!(
            sender.send(Change::ResourceUpdated("acme://report".into())),
            Err(SendChangeError::Invalid(_))
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        let options = crate::SessionOptions {
            prompts: Some(prompts.clone()),
            resources: Some(resources.clone()),
            ..crate::SessionOptions::default()
        };
        let (sender, receiver) = channel(&options, Wakeup::current());
        sender.send(Change::Prompts(prompts)).unwrap();
        sender.send(Change::Resources(resources)).unwrap();
        sender
            .send(Change::ResourceUpdated("acme://report".into()))
            .unwrap();
        assert_eq!(receiver.try_iter().count(), 3);
    }

    #[test]
    fn subscriptions_apps_only_sender_accepts_resource_replacements() {
        let options = crate::SessionOptions {
            apps: Some(Arc::new(
                crate::AppsCatalog::new(vec![crate::UiResource::new(
                    "ui://acme/status",
                    "Status",
                    "<p>Healthy</p>",
                )])
                .unwrap(),
            )),
            ..crate::SessionOptions::default()
        };
        let (sender, receiver) = channel(&options, Wakeup::current());
        let resources = Arc::new(
            crate::ResourceCatalog::new(
                vec![crate::Resource::new("acme://report", "Report")],
                vec![],
            )
            .unwrap(),
        );
        sender.send(Change::Resources(resources.clone())).unwrap();
        let Change::Resources(queued) = receiver.try_recv().unwrap().change else {
            panic!("resource replacement")
        };
        assert!(Arc::ptr_eq(&resources, &queued));
    }
}
