//! One or more reviewed values and their private delivery leases.
use super::{Error, Field, Secret};
use crate::dispatch::context::files::Bundle;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub enum Values {
    Single(Secret),
    Fields(BTreeMap<String, Secret>),
}

impl Values {
    pub(super) fn check(&self, fields: &[Field]) -> Result<(), Error> {
        match self {
            Self::Single(_) if fields.is_empty() => Ok(()),
            Self::Fields(items) if !items.is_empty() => {
                let mut count = 0;
                let mut remaining = crate::storage::LIMIT;
                for field in fields {
                    if let Some(secret) = items.get(&field.name) {
                        remaining = remaining
                            .checked_sub(secret.expose().len() as u64)
                            .ok_or(Error::Limit)?;
                        count += 1;
                    } else if !field.optional {
                        return Err(Error::Fields);
                    }
                }
                if count != items.len() {
                    return Err(Error::Fields);
                }
                Ok(())
            }
            _ => Err(Error::Fields),
        }
    }

    pub(super) fn files(&self, parent: &Path) -> Result<Files, Error> {
        let prepare = |secret: &Secret| {
            Bundle::prepare(parent, crate::storage::LIMIT, secret.expose(), |_| Ok(None))
                .map_err(|_| Error::Files)
        };
        let mut documents = BTreeMap::new();
        match self {
            Self::Single(secret) => {
                documents.insert(None, prepare(secret)?);
            }
            Self::Fields(values) => {
                for (name, secret) in values {
                    documents.insert(Some(name.clone()), prepare(secret)?);
                }
            }
        }
        let files = Files(documents);
        files.paths()?;
        Ok(files)
    }
}

/// Retain until the authorized reader finishes. Drop removes the original
/// unchanged files. Check the paths again immediately before handoff.
pub struct Files(BTreeMap<Option<String>, Bundle>);

impl Files {
    /// Return a verified snapshot keyed by field name, or None for a single value.
    ///
    /// # Errors
    /// A changed or unavailable document invalidates the entire snapshot.
    pub fn paths(&self) -> Result<BTreeMap<Option<String>, PathBuf>, Error> {
        self.0
            .iter()
            .map(|(name, file)| {
                let path = file.verify().map_err(|_| Error::Files)?;
                Ok((name.clone(), path.context.clone()))
            })
            .collect()
    }

    /// A separately authorized paste bypasses a request card. Supply a
    /// private parent on the host. No thread text or message is produced.
    ///
    /// # Errors
    /// Rejects pasted text above 4096 UTF-16 units and unsafe storage.
    pub fn pasted(parent: &Path, value: Secret) -> Result<Self, Error> {
        if value.expose().encode_utf16().count() > 4096 {
            return Err(Error::Limit);
        }
        Values::Single(value).files(parent)
    }
}
