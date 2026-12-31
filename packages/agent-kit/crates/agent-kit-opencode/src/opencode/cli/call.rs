//! CLI transport for reviewed, nonsecret requests.
use super::{Arguments, Connection, Error};

pub enum Route<'a> {
    /// The running server resolves the operation against its own schema.
    Operation {
        id: &'a str,
        parameters: &'a [(&'a str, &'a str)],
    },
    /// A server-relative path, including any already encoded query.
    Raw { method: &'a str, path: &'a str },
}

/// The command line may be visible to other processes. Keep private
/// payloads and credentials in the direct HTTP client.
pub struct Call<'a> {
    pub route: Route<'a>,
    pub headers: &'a [(&'a str, &'a str)],
    pub data: Option<&'a str>,
}

impl Call<'_> {
    /// # Errors
    /// Rejects invalid targets, unsupported methods, ambiguous parameter
    /// names, invalid headers, credential headers and embedded NULs.
    pub fn arguments(&self, connection: Connection<'_>) -> Result<Arguments, Error> {
        let mut args = Arguments::default();
        args.words(&["api"]);
        match self.route {
            Route::Operation { id, parameters } => {
                args.value(id.as_ref())?;
                args.pairs("--param", parameters)?;
            }
            Route::Raw { method, path } => {
                let method = method.to_ascii_uppercase();
                if !matches!(
                    method.as_str(),
                    "DELETE" | "GET" | "HEAD" | "OPTIONS" | "PATCH" | "POST" | "PUT"
                ) || !path.starts_with('/')
                    || path.starts_with("//")
                    || path.contains(['\\', '#'])
                    || path.chars().any(char::is_control)
                {
                    return Err(Error::Argument);
                }
                args.words(&[&method, path]);
            }
        }
        if self.headers.len() > 100 {
            return Err(Error::Argument);
        }
        for &(name, value) in self.headers {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
                || value.contains(['\0', '\r', '\n'])
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "authorization" | "proxy-authorization" | "cookie" | "x-api-key"
                )
            {
                return Err(Error::Argument);
            }
            args.attached("--header", Some(&format!("{name}:{value}")))?;
        }
        args.attached("--data", self.data)?;
        args.connection(connection)?;
        Ok(args)
    }
}
