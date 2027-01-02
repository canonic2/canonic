# Use Connection Kit

1. Choose a stable account identity and an exact resource URL. Keep the
   definition in trusted application configuration.
2. [Connect the account](accounts.md) with a credential store or choose
   anonymous access explicitly. For an interactive login, see [OAuth](oauth.md).
3. Bind aliases for the current run. Give each alias just the HTTP methods or
   MCP tools it needs. Check permissions before starting work.
4. [Authorize a request](accounts.md#make-a-request) just before sending it.
   Keep the grant inside your trusted transport.
5. Serialize refresh, replacement and sign-out for a given account. The host
   is responsible for consent, account selection, expiry, persistence of
   non-secret metadata and coordination between processes.

## Use existing credentials

See [Named credentials](credentials.md) for password managers, encrypted
files, infrastructure secrets, revocable access and sign-in. To have people
save their own website logins, [add the credential command](setup.md).

## Choose a store

The default `native` feature provides `store::system("acme-orders")`. Choose
a stable service name unique to your application. It uses Keychain on macOS,
Credential Manager on Windows and Secret Service on Linux. A missing or
locked store returns an error. The library never silently chooses file or
memory storage. Hosts that only need `store::Memory` or a custom
`CredentialStore` can set `default-features = false`.

To keep a single value such as a password, use `store::entries` with a service
name of its own. Each value holds at most `store::ENTRY_BYTES`.

Use an isolated memory store with synthetic secrets in tests. Its
`set_failures` method simulates unavailable, locked and failed-write states.
Use a different store or service namespace for each trust boundary.
