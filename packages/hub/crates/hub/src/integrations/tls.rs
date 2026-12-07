//! The one rustls crypto provider for Hub's HTTPS clients: aws-lc-rs, offering
//! post-quantum hybrid key exchange first.
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use std::sync::{Arc, LazyLock};

static PROVIDER: LazyLock<Arc<CryptoProvider>> =
    LazyLock::new(|| Arc::new(aws_lc_rs::default_provider()));

/// The shared provider.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::clone(&PROVIDER)
}

/// ureq TLS settings that use the shared provider; callers add roots.
pub(crate) fn ureq() -> ureq::tls::TlsConfigBuilder {
    ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(provider())
}
