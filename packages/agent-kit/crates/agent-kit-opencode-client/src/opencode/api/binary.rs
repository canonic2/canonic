//! Raw-body requests with an explicit host-supplied byte source.
use super::{Api, Error, Request};

pub const MEDIA_TYPE: &str = "application/octet-stream";

/// The transport must use the bytes as the complete body with the advertised
/// media type. Empty bytes are a present zero-length payload.
pub struct Upload<'a> {
    pub request: Request,
    pub bytes: &'a [u8],
}

impl Api<'_> {
    /// Bind an operation that accepts a binary body. Inspect the request
    /// before sending. No JSON conversion or encoding is applied.
    ///
    /// # Errors
    /// Rejects missing operations, invalid parameters and nonbinary routes.
    pub fn upload<'a>(
        &self,
        operation: &str,
        ids: &[(&str, &str)],
        query: Vec<(String, String)>,
        bytes: &'a [u8],
    ) -> Result<Upload<'a>, Error> {
        let op = self.operations.get(operation).ok_or(Error::Operation)?;
        if !op.definition["requestBody"]["content"][MEDIA_TYPE].is_object() {
            return Err(Error::Catalog);
        }
        let request = self.bind(operation, ids, query, None, true)?;
        Ok(Upload { request, bytes })
    }
}
