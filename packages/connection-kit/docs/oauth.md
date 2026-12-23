# Sign in with OAuth

Use the blocking functions in `canonic_connection_kit::oauth` on a worker
thread. The host chooses the trusted resource and provider, opens the
browser, receives the callback and maintains login state. The kit supplies
the protocol operations.

## Browser sign-in

1. Create an `Http` client with a request timeout. `Http::with_tls` also
   accepts a client name, user agent, TLS configuration and proxy policy.
   Redirects are disabled.
2. For an MCP resource, pass the parsed bearer challenge, when present, to
   `discover`. Review the returned issuer, registration endpoint and scopes
   against your application's policy before using them.
3. Supply a `Client` for the provider or call `register` if the provider
   supports dynamic registration. Use the same redirect URI during
   registration and token exchange.
4. Create a fresh `Pkce::new()` and `random_state()` for this login.
   Bind state, resource, redirect URI, issuer and verifier to the pending
   login. Open `authorization_url` in the user's browser.
5. Check the callback, including the original state and expected issuer.
   Consume the pending login once. Pass the authorization code, client,
   resource and PKCE verifier to `exchange`.
6. Record the expiry and granted scopes. Save the returned access token,
   optional refresh token and any client secret through the
   [credential store](accounts.md). The optional `account` label is for
   display. Choose a stable internal account ID independently.

## Device sign-in

For a provider with a device endpoint, call `request_device`. Validate the
verification address against provider policy and show the user the address
and user code. Keep the polling code private. Wait the supplied interval
between `poll_device` calls. Continue on `Pending`, increase the interval
on `SlowDown`, and stop on approval, cancellation, expiry or a terminal
error. Save an approved token set as for browser sign-in.

## Refresh and sign out

Coordinate refreshes by account. Recheck expiry after taking the lock.
Call `refresh` once with the current token and the same resource. Save a
rotated token before releasing waiting requests. On `OutcomeUnknown` a
single-use token or code may have been consumed. Obtain a new login.
Handle a rejected grant separately from temporary transport failures.

`revoke` sends the token and type hint when a revocation endpoint is
available. It returns success without a request if there is no endpoint.
Keep the local deletion decision explicit, including after a network error.
