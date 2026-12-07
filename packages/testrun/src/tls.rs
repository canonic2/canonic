//! The one rustls crypto provider: aws-lc-rs, offering post-quantum hybrid
//! key exchange first. It is also the process default, so libraries that
//! consult that default (ureq, idevice) negotiate the same way.
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use std::sync::{Arc, LazyLock};

static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    let provider = aws_lc_rs::default_provider();
    // Fails only when a default is already installed, which then stays.
    let _ = provider.clone().install_default();
    Arc::new(provider)
});

/// The shared provider, installing it as the process default on first use.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::clone(&PROVIDER)
}

/// ureq TLS settings that use the shared provider with ureq's own defaults.
pub(crate) fn ureq() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(provider())
        .build()
}
