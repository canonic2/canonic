# Connection Kit

Give each run a short list of accounts and operations it can use. The caller
supplies a local name such as `orders`. Your application chooses the
destination, stores the credentials and decides who may use the account.
`canonic-connection-kit` supplies scoped HTTP and MCP requests, OAuth
exchanges and adapters for native credential stores. Enable `providers`
to [bind named credentials](docs/credentials.md) from password managers,
cloud services and encrypted files and grant time-limited access. Enable
`setup` to [let people save website logins](docs/setup.md) from your
command-line application.
Use [private sign-in](docs/private-sign-in.md) to authorize one operation
on an isolated controller. The [provider guide](docs/credentials.md#direct-readers)
lists optional SDKs, discovery and authentication support.

## Add the library

Use Rust 1.102 or newer. Add the dependency to your `Cargo.toml`.

```toml
[dependencies]
canonic-connection-kit = "0.2.0"
```

Bind a read-only example account with no credentials. This example checks
access without sending a request.

```rust
use canonic_connection_kit::{
    Access, Account, Authentication, Connections, Error, Method, Operation,
    store::Memory,
};
use std::sync::Arc;

fn orders() -> Result<Connections, Error> {
    let account = Account::new(
        "acme", "public", "https://example.com/orders", Authentication::Anonymous,
    )?;
    let mut connections = Connections::new(Arc::new(Memory::default()));
    connections.bind("orders", account, Access::Http([Method::Get].into()))?;
    assert!(connections.allows("orders", Operation::Http(Method::Get)));
    assert!(!connections.allows("orders", Operation::Http(Method::Delete)));
    Ok(connections)
}
```

## Choose a component

The main library re-exports account types at the crate root and exposes
`oauth` and `store`. The `providers` feature adds both `providers` and
`credentials`, and `setup` adds `setup` as well. For a smaller dependency,
choose a component directly.

| Crate | Use |
| --- | --- |
| `canonic-connection-kit-accounts` | Bind account aliases and authorize HTTP and MCP requests |
| `canonic-connection-kit-credentials` | Delegate scoped access to a credential and revoke it |
| `canonic-connection-kit-oauth` | Discover providers and handle OAuth exchanges without native storage |
| `canonic-connection-kit-providers` | Resolve a typed secret reference with host-approved resources |
| `canonic-connection-kit-setup` | Add a `credential` command and use the website logins people save with it |
| `canonic-connection-kit-store` | Use memory or native credential storage without an HTTP client |

## Guides

- [Connection guide](docs/README.md) covers storage, requests and sign-in.
- [Development](DEVELOPMENT.md) describes the crate, features and checks.
- [License](LICENSE) and [changelog](CHANGELOG.md)
