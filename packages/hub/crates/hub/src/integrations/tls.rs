//! Hub prefers hybrid key exchange for third-party HTTPS and requires it
//! for controller and edge connections.
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use std::{
    path::Path,
    sync::{Arc, LazyLock},
};
use ureq::tls::{Certificate, RootCerts};

static PROVIDER: LazyLock<Arc<CryptoProvider>> =
    LazyLock::new(|| Arc::new(aws_lc_rs::default_provider()));

/// Both ends of the hosted proxy protocol support the same hybrid group.
pub(crate) fn proxy_provider() -> Arc<CryptoProvider> {
    static PROXY: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
        let mut provider = aws_lc_rs::default_provider();
        provider.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
        provider
            .cipher_suites
            .retain(|suite| matches!(suite, rustls::SupportedCipherSuite::Tls13(_)));
        Arc::new(provider)
    });
    Arc::clone(&PROXY)
}

pub(crate) fn proxy(ca: Option<&Path>) -> anyhow::Result<ureq::tls::TlsConfig> {
    let roots = match ca {
        Some(path) => RootCerts::from([Certificate::from_pem(&std::fs::read(path)?)?]),
        None => RootCerts::WebPki,
    };
    Ok(ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(proxy_provider())
        .root_certs(roots)
        .build())
}

/// The shared provider.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::clone(&PROVIDER)
}

/// ureq TLS settings that use the shared provider; callers add roots.
pub(crate) fn ureq() -> ureq::tls::TlsConfigBuilder {
    ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(provider())
}
