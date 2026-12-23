# Bind accounts and make requests

## Connect an account

Construct an `Account` with the provider ID, stable account ID, exact
endpoint and authentication method. Use HTTPS. HTTP is accepted for
`localhost`, `127.0.0.1` and `[::1]`. Omit URL credentials, queries and
fragments. The normalized URL, including its path, contributes to the
opaque key returned by `id()`. Include the issuer, client or tenant in the
provider identifier when those separate authorization domains.

- `Authentication::Bearer` uses an OAuth access token or a bearer value.
- `Authentication::ApiKey` sends the value in the `X-API-Key` header.
- `Authentication::Anonymous` never opens the credential store.

Store operations are synchronous. If you use a native store from an async
host, perform the lookup on a blocking worker and check the remaining
deadline before dispatch.

Pass a `store::Secret` from your login flow to `connect`. Its access token
must contain only visible ASCII characters without spaces. A token set may
also contain a refresh token and client secret. Keep it out of configuration,
logs, command lines and workflow values. On replacement, retain any refresh
token that the provider still expects you to use.

```rust
use canonic_connection_kit::{
    Access, Account, Authentication, Connections, Error,
    store::{CredentialStore, Secret},
};
use std::sync::Arc;

fn connect(
    store: Arc<dyn CredentialStore>,
    secret: &Secret,
) -> Result<Connections, Error> {
    let account = Account::new(
        "acme", "buyer-1", "https://example.com/mcp", Authentication::Bearer,
    )?;
    account.connect(store.as_ref(), secret)?;
    let mut connections = Connections::new(store);
    let tools = ["list_orders".to_owned()].into();
    connections.bind("orders", account, Access::Mcp(tools))?;
    Ok(connections)
}
```

## Make a request

Create a fresh `Connections` for each run. Alias names are case sensitive
and accept ASCII letters, digits, `-` and `_`. Binding the same name twice
fails. Each allow list covers exactly one protocol. The same account may
have several aliases with different permissions.

`allows` checks the alias and operation without reading a credential.
`authorize` checks both again and loads the current credential. A missing
secret fails the request. Each grant is consumed once.

- For HTTP use `Operation::Http(Method::Get)` or `Post`, `Put`, `Patch`,
  `Delete`. Call `grant.http(body, timeout)` on a blocking thread with a
  positive timeout. Pass `None` for GET and DELETE. Other methods can send
  a JSON value. The client uses the exact endpoint, bypasses ambient
  proxies and returns redirects and non-success statuses for you to handle.
  The body is at most 4 MiB. It becomes JSON, UTF-8 text or null when empty.
- For MCP use `Operation::Mcp("list_orders")`. Pass `grant.mcp` a trusted
  async callback that receives the fixed endpoint, exact tool and optional
  sensitive header. The callback must disable redirects, bound the request,
  keep the header private and return a JSON result. Await the grant to get
  its checked response.

Both paths reject a credential echoed in a JSON key or text value. This
check cannot recognize arbitrary transformations of a secret. Treat
responses as untrusted data. Validate the result before using it and
keep private data out of traces. A lost reply can follow a successful
write. Check the remote state before deciding whether to try again.

## Sign out

Stop new dispatches and finish or cancel outstanding work. If the provider
supports it, [revoke](oauth.md#refresh-and-sign-out) the remote token. Call
`account.disconnect(store)` to delete local credentials and remove the
run's alias bindings by discarding its `Connections`. Local deletion alone
cannot invalidate a request that has already received a grant.
