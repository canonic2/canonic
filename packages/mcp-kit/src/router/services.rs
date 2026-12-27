//! Resolve application-owned services once, while registering typed routes.

use super::{Context, Route};
use schemars::JsonSchema;
use std::{
    any::{Any, TypeId, type_name},
    collections::{HashMap, hash_map::Entry},
    sync::Arc,
};

/// Application services keyed by their exact Rust type. Each route keeps
/// its service alive independently of this registry. Use distinct newtypes
/// for two services of the same underlying type.
#[derive(Default)]
pub struct Services {
    values: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

/// A server configuration error detected before publishing a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// A service of this type was already registered.
    #[error("duplicate service {0}")]
    Duplicate(&'static str),
    /// The handler requires a service that was never registered.
    #[error("missing service {0}")]
    Missing(&'static str),
}

impl Services {
    /// Shares this instance across routes registered with [`Self::typed`].
    ///
    /// # Errors
    /// Returns [`ServiceError::Duplicate`] without replacing the original.
    pub fn register<S: Send + Sync + 'static>(&mut self, service: S) -> Result<(), ServiceError> {
        match self.values.entry(TypeId::of::<S>()) {
            Entry::Occupied(_) => Err(ServiceError::Duplicate(type_name::<S>())),
            Entry::Vacant(entry) => {
                entry.insert(Arc::new(service));
                Ok(())
            }
        }
    }

    /// Builds a [`Route::typed`] with an injected service. Only `I` and `O`
    /// contribute to the schemas. Bundle related dependencies in one struct.
    /// The handler still owns authorization for each request.
    ///
    /// # Errors
    /// Returns [`ServiceError::Missing`] if `S` has no binding in this registry.
    pub fn typed<I, O, S>(
        &self,
        name: impl Into<String>,
        description: impl Into<String>,
        invoke: impl Fn(I, &Context, &S) -> Result<O, String> + Send + Sync + 'static,
    ) -> Result<Route, ServiceError>
    where
        I: serde::de::DeserializeOwned + JsonSchema,
        O: serde::Serialize + JsonSchema,
        S: Send + Sync + 'static,
    {
        let service = self
            .values
            .get(&TypeId::of::<S>())
            .cloned()
            .and_then(|value| value.downcast::<S>().ok())
            .ok_or_else(|| ServiceError::Missing(type_name::<S>()))?;
        Ok(Route::typed(name, description, move |input, context| {
            invoke(input, context, &service)
        }))
    }
}
