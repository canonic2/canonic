//! Content-addressed media and desktop browser attachment upgrades.
pub mod browser;
use super::{Api, Error, Request, checked::bind};
use sha2::{Digest, Sha256};

/// One complete verified representation. An unverified 304 is never a
/// reason to reuse an existing cache entry.
pub struct Media {
    hash: String,
    bytes: Vec<u8>,
}

fn canonical(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Media {
    /// Extract the canonical digest of a content-addressed session
    /// asset. Check visibility in the current account and session before
    /// any lookup. A file key or blob ID uses a different read path.
    #[must_use]
    pub fn asset_hash(asset: &serde_json::Value) -> Option<&str> {
        asset["key"]
            .as_str()?
            .strip_prefix("sha256:")
            .filter(|hash| canonical(hash))
    }

    /// Verify the complete bytes against the exact requested SHA-256 digest
    /// before use. Supply bounded content after decoding HTTP compression.
    ///
    /// # Errors
    /// Rejects content with a different digest.
    pub fn verify(hash: &str, bytes: Vec<u8>) -> Result<Self, Error> {
        if crate::storage::hex(&Sha256::digest(&bytes)) != hash {
            return Err(Error::Response);
        }
        Ok(Self {
            hash: hash.into(),
            bytes,
        })
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Serve only while an authorized stored reference remains. The host
    /// sets Cache-Control and Vary according to its own disclosure policy.
    ///
    /// # Errors
    /// Rejects an inaccessible reference or a changed identity. Supply
    /// parsed entity tags for conditional requests.
    pub fn serve<'a>(
        &'a self,
        hash: &str,
        visible: impl FnOnce(&str) -> bool,
        tags: &[&str],
    ) -> Result<Content<'a>, Error> {
        if self.hash != hash || !visible(hash) {
            return Err(Error::Parameters);
        }
        let etag = format!("\"{hash}\"");
        let fresh = tags.iter().any(|tag| {
            let tag = tag.trim();
            tag == "*"
                || tag
                    .strip_prefix("W/")
                    .or_else(|| tag.strip_prefix("w/"))
                    .unwrap_or(tag)
                    == etag
        });
        Ok(Content {
            etag,
            body: (!fresh).then_some(self.bytes.as_slice()),
        })
    }
}

pub struct Content<'a> {
    pub etag: String,
    /// `None` means 304. A present empty slice is a complete 200.
    pub body: Option<&'a [u8]>,
}

/// Keep the RPC-issued ticket out of query strings and diagnostics.
pub struct Attachment {
    target: String,
    value: String,
    expires: u64,
}

impl Attachment {
    /// Capture an attachment-bound ticket from a trusted authenticated RPC
    /// result. Use the same monotonic clock for the deadline and upgrade.
    ///
    /// # Errors
    /// Rejects missing identities or invalid header values.
    pub fn new(target: &str, value: String, expires: u64) -> Result<Self, Error> {
        if target.trim().is_empty()
            || value.is_empty()
            || !value.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            target: target.into(),
            value,
            expires,
        })
    }
}

impl Api<'_> {
    /// Prepare a read for a referenced media object. Pin its origin and
    /// validate any cache hit against this digest.
    ///
    /// # Errors
    /// Refuses a noncanonical digest or unsupported operation.
    pub fn media(&self, hash: &str) -> Result<Request, Error> {
        if !canonical(hash) {
            return Err(Error::Parameters);
        }
        bind(
            self,
            "experimental.media.get",
            "GET",
            &[("hash", hash)],
            vec![],
            None,
        )
    }

    /// Consume the attachment grant to request a binary socket upgrade
    /// on the issuing server. The host handles the attachment protocol and
    /// must suppress logging, redirects and replay of the supplied header.
    ///
    /// # Errors
    /// Refuses expired or unrelated grants before calling the host.
    pub fn browser_upgrade<T>(
        &self,
        target: &str,
        grant: Attachment,
        now: u64,
        connect: impl FnOnce(Request, &'static str, String) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if grant.target != target || now >= grant.expires {
            return Err(Error::Parameters);
        }
        let request = bind(
            self,
            "experimental.browser.tunnel",
            "GET",
            &[],
            vec![],
            None,
        )?;
        connect(request, "x-opencode-browser-ticket", grant.value)
    }
}
