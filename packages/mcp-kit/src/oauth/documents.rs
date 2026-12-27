//! Consumer-pinned Client ID Metadata Documents and public key sets.

use super::{
    ClientResolver, DocumentClientGrants, MAX_CLIENTS, SigningAlgorithm,
    client::{self, ClientKeys},
    jose,
};
use std::collections::HashMap;

/// Why a client metadata snapshot was refused.
#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    /// Invalid, duplicate or excessive client identity.
    #[error("expected a unique HTTPS client document ID with a path, within the client limit")]
    Client,
    /// The client document does not fit the supported metadata profile.
    #[error("{0}")]
    Document(&'static str),
    /// Invalid, missing or unexpected separately supplied keys.
    #[error("supply a usable public key set only for a client that declares jwks_uri")]
    Keys,
}

struct Document {
    bytes: Vec<u8>,
    keys: Option<(String, Vec<u8>)>,
}

/// A local [`ClientResolver`] with no retrieval or fallback. Install with
/// [`super::AuthorizationServer::with_resolver`] after populating the snapshot.
#[derive(Default)]
pub struct ClientDocuments {
    clients: HashMap<String, Document>,
}

impl ClientDocuments {
    /// Pins a trusted document to its exact HTTPS client identifier. When
    /// the document uses a remote `jwks_uri`, supply the corresponding public
    /// JWKS here. The server still applies its configured algorithms and grants.
    ///
    /// # Errors
    /// Refuses invalid or duplicate IDs, more than [`MAX_CLIENTS`] clients,
    /// invalid metadata and inconsistent public keys before changing the set.
    pub fn insert(
        &mut self,
        client_id: &str,
        bytes: &[u8],
        remote_keys: Option<&[u8]>,
    ) -> Result<(), DocumentError> {
        if !client::is_document_id(client_id)
            || self.clients.contains_key(client_id)
            || self.clients.len() >= MAX_CLIENTS
        {
            return Err(DocumentError::Client);
        }
        let client = client::from_document(
            client_id,
            bytes,
            DocumentClientGrants::default(),
            &[
                SigningAlgorithm::Es256,
                SigningAlgorithm::Rs256,
                SigningAlgorithm::MlDsa65,
            ],
        )
        .map_err(DocumentError::Document)?;
        let keys = match (client.keys, remote_keys) {
            (Some(ClientKeys::Remote(uri)), Some(keys))
                if jose::key_set(keys).is_ok_and(|set| !set.is_empty()) =>
            {
                Some((uri, keys.to_vec()))
            }
            (None | Some(ClientKeys::Inline(_)), None) => None,
            _ => return Err(DocumentError::Keys),
        };
        self.clients.insert(
            client_id.into(),
            Document {
                bytes: bytes.to_vec(),
                keys,
            },
        );
        Ok(())
    }
}

impl ClientResolver for ClientDocuments {
    fn resolve(&self, client_id: &str) -> Result<Vec<u8>, String> {
        self.clients
            .get(client_id)
            .map(|d| d.bytes.clone())
            .ok_or_else(|| "Unknown client metadata document".into())
    }

    fn resolve_jwks(&self, client_id: &str, jwks_uri: &str) -> Result<Vec<u8>, String> {
        self.clients
            .get(client_id)
            .and_then(|d| d.keys.as_ref())
            .filter(|(uri, _)| uri == jwks_uri)
            .map(|(_, bytes)| bytes.clone())
            .ok_or_else(|| "Unknown client key set".into())
    }
}
