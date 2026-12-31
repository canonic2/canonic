//! Convert browser session state into the HTTP capability's plain options.
#[cfg(test)]
mod tests;
use super::{
    contract::{ContextOptions, Request},
    http,
};
impl ContextOptions {
    pub fn http_options(&self) -> http::Options {
        http::Options {
            client_certificates: self.client_certificates.clone(),
            proxy: self.proxy.clone().map(http::Proxy::from),
            http_credentials: self.http_credentials.clone(),
            ignore_https_errors: self.ignore_https_errors,
            user_agent: self.user_agent.clone(),
            base_url: self.base_url.clone(),
            ..Default::default()
        }
    }
}
pub(crate) trait RouteFetch: Sized {
    fn route_fetch_options(&self) -> Option<http::RouteFetchOptions>;
}

impl RouteFetch for Request {
    fn route_fetch_options(&self) -> Option<http::RouteFetchOptions> {
        let Self::RouteFetch {
            max_redirects,
            max_retries,
            timeout_ms,
            overrides,
            ..
        } = self
        else {
            return None;
        };
        Some(http::RouteFetchOptions {
            max_redirects: *max_redirects,
            max_retries: *max_retries,
            timeout_ms: *timeout_ms,
            overrides: overrides.clone(),
        })
    }
}
