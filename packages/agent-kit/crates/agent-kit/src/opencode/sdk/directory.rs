//! Optional directory binding for unary SDK operations. The caller
//! authorizes the host, project and exact operation before dispatch.
use super::{Error, Headers, Host, Input, Output, Target, Ticket};
#[cfg(feature = "relay")]
use crate::opencode::{api::remote::Package, policy::Policies};
use serde_json::{Value, json};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

/// The host's current set of directory bindings. Capture this before
/// dispatching `location.get` to detect invalidation during discovery.
#[derive(Clone)]
pub struct Directories(Weak<()>);

impl Host {
    #[must_use]
    pub fn directories(&self) -> Directories {
        Directories(Arc::downgrade(&self.directories))
    }

    /// Retire all directory bindings and outstanding lookups on this
    /// host before global reload, credential changes or after event loss.
    /// Cancel pending calls separately. This sends no remote request.
    pub fn invalidate_directories(&mut self) {
        self.directories = Arc::new(());
    }
}

/// A location verified by the application on one SDK host. Clones
/// share invalidation. Paths are opaque server names, not local paths.
#[derive(Clone)]
pub struct Directory {
    owner: Directories,
    info: Arc<Value>,
    current: Arc<AtomicBool>,
}

/// Operations which retire the resolved project before dispatch.
pub enum Change<'a> {
    /// Initialize a repository in the server's resolved project directory.
    Initialize(&'a str),
    /// Drop the loaded location and its services.
    Evict,
}

/// Expected result of a location-aware SDK method.
#[derive(Clone, Copy)]
pub enum Reply {
    /// Verify the returned location and expose only the data field.
    Data,
    /// Read bytes. The server does not echo the directory in this case.
    Bytes,
    /// Require an absent result, distinct from a JSON null.
    Empty,
}

impl Directories {
    /// Bind a reviewed `location.get` result to its originating host.
    ///
    /// # Errors
    /// Rejects a retired lookup, unexpected directory or missing project.
    pub fn bind(&self, expected: &str, info: Value) -> Result<Directory, Error> {
        if self.0.strong_count() == 0 {
            return Err(Error::Request);
        }
        if expected.is_empty()
            || expected.contains('\0')
            || info["directory"] != expected
            || ["id", "directory", "canonical"]
                .iter()
                .any(|&key| info["project"][key].as_str().is_none_or(str::is_empty))
        {
            return Err(Error::Response);
        }
        Ok(Directory {
            owner: self.clone(),
            info: Arc::new(info),
            current: Arc::new(AtomicBool::new(true)),
        })
    }
}

impl Directory {
    /// Bind a current, approved `location.get` result. For lookups that
    /// can overlap invalidation, use [`Host::directories`] before dispatch.
    ///
    /// # Errors
    /// Refuses an unexpected directory or incomplete project identity.
    pub fn bind(host: &Host, expected: &str, info: Value) -> Result<Self, Error> {
        host.directories().bind(expected, info)
    }

    #[must_use]
    pub fn project(&self) -> &Value {
        &self.info["project"]
    }

    /// Retire this binding after a location shutdown, event gap, reload
    /// or account change. Cancel outstanding tickets on the host as well.
    pub fn invalidate(&self) {
        self.current.store(false, Ordering::Release);
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if self.current.load(Ordering::Acquire) && self.owner.0.strong_count() != 0 {
            Ok(())
        } else {
            Err(Error::Request)
        }
    }

    fn check_owner(&self, host: &Host) -> Result<(), Error> {
        self.check()?;
        if !self.owner.0.ptr_eq(&host.directories().0) {
            return Err(Error::Request);
        }
        Ok(())
    }

    /// Start an authorized operation that changes directory identity.
    /// Quiesce other calls first. All this host's existing bindings and
    /// outstanding lookups retire before dispatch, even on a lost reply.
    /// Expect an undefined result. Resolve the directory again after
    /// reconciling the outcome.
    ///
    /// # Errors
    /// Refuses a different host, retired scope, invalid provider or
    /// unsuccessful dispatch. Reconcile before any further changes.
    pub async fn change(
        &self,
        host: &mut Host,
        change: Change<'_>,
        headers: &Headers,
    ) -> Result<Ticket, Error> {
        self.check_owner(host)?;
        let mut args = json!({"location":{"directory":self.info["directory"]}});
        let method = match change {
            Change::Initialize(provider) => {
                if provider.trim().is_empty() || provider.contains('\0') {
                    return Err(Error::Request);
                }
                args["provider"] = provider.into();
                "vcs.init"
            }
            Change::Evict => "debug.location.evict",
        };
        host.invalidate_directories();
        host.start(Target::Operation(method), Input::Json(&args), headers)
            .await
    }

    /// Dispatch an approved package update from a fresh `plugin.check`
    /// or `plugin.list` response. Use the complete, unwrapped SDK response
    /// including the location from this host. Resolve each target identity
    /// independently. Quiesce other requests before dispatch. Every location
    /// on this host retires, even if only part of the batch changes.
    /// Require `Poll::Complete(Output::Undefined)` and recheck the inventory
    /// on a newly resolved directory before using updated plugins.
    ///
    /// # Errors
    /// Refuses a retired or different host, mismatched response, empty or
    /// ambiguous sources, existing updates, denial and failed dispatch.
    #[cfg(feature = "relay")]
    pub async fn update_plugins(
        &self,
        host: &mut Host,
        inventory: &Value,
        packages: &[Package<'_>],
        policies: &Policies,
        approve: impl FnOnce(&[Package<'_>]) -> bool,
        headers: &Headers,
    ) -> Result<Ticket, Error> {
        self.check_owner(host)?;
        if inventory["location"]["directory"] != self.info["directory"] {
            return Err(Error::Response);
        }
        let rows = inventory["data"].as_array().ok_or(Error::Response)?;
        let targets =
            Package::sdk_targets(rows, packages, policies, approve).map_err(|_| Error::Request)?;
        let args = json!({"location":{"directory":self.info["directory"]},"targets":targets});
        self.check_owner(host)?;
        host.invalidate_directories();
        host.start(
            Target::Operation("plugin.update"),
            Input::Json(&args),
            headers,
        )
        .await
    }

    /// Add this location to the arguments of a reviewed directory-scoped
    /// operation. Use `Host::poll` and `Host::cancel` as usual. Paths,
    /// commands, destinations and contents still require host authorization.
    /// This binding does not confine filesystem or process access.
    ///
    /// # Errors
    /// Refuses another host, stale bindings, non-object inputs, a second
    /// location or an unsuccessful dispatch. Never retry a lost write.
    pub async fn start(
        &self,
        host: &mut Host,
        operation: &str,
        fields: Input<'_>,
        headers: &Headers,
        reply: Reply,
    ) -> Result<Ticket, Error> {
        self.check_owner(host)?;
        let (mut object, upload) = match fields {
            Input::Omitted => (json!({}), None),
            Input::Json(value) => (value.clone(), None),
            Input::Bytes {
                object,
                field,
                data,
            } => (object.clone(), Some((field, data))),
        };
        if !object.is_object() || object.get("location").is_some() {
            return Err(Error::Request);
        }
        object["location"] = json!({"directory":self.info["directory"]});
        let input = match upload {
            Some((field, data)) => Input::Bytes {
                object: &object,
                field,
                data,
            },
            None => Input::Json(&object),
        };
        let mut ticket = host
            .start(Target::Operation(operation), input, headers)
            .await?;
        ticket.binding = Some((self.clone(), reply));
        Ok(ticket)
    }

    pub(super) fn unpack(&self, reply: Reply, output: Output) -> Result<Output, Error> {
        match (reply, output) {
            (Reply::Data, Output::Json(mut result))
                if result["location"]["directory"] == self.info["directory"]
                    && result.get("data").is_some() =>
            {
                Ok(Output::Json(result["data"].take()))
            }
            (Reply::Bytes, output @ Output::Bytes(_))
            | (Reply::Empty, output @ Output::Undefined) => Ok(output),
            _ => Err(Error::Response),
        }
    }
}

impl Ticket {
    pub(super) fn check_binding(&self) -> Result<(), Error> {
        if let Some((directory, _)) = &self.binding {
            directory.check()?;
        }
        Ok(())
    }
}
