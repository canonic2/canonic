# Private sign-in

Enable the `providers` feature of `canonic-connection-kit`.
Run the controller on a dedicated host or VM. Give the agent only a client
certificate and access to the sign-in port. Keep the controller's disk,
shell, process memory, debugging ports, display, clipboard, browser files,
network captures and logs outside the agent's access. Do not share a desktop,
forward the browser's debugging socket or mount the controller's home in
the agent VM. Disable screen recording, request logging and tracing there.
Never log provider replies, URLs with secrets, screenshots or browser state.

The channel protects a preapproved operation across that boundary. It
cannot protect credentials against an administrator of the controller,
the receiving site or a driver that publishes them. Running both sides
under one user on one desktop does not provide isolation.

## Authorize one request

1. Provision separate TLS identities. Keep each private key on its owner.
   Use a client certificate per principal and a server certificate with
   the controller's DNS name. Supply DER certificates, leaf first, and a
   matching private key through `credentials::remote::Identity`.
2. On the controller, bind a login or a mediated provider to an exact
   origin. Call `Broker::approve_sign_in` with the alias, principal, origin,
   expiry and `remote::Client` containing the client trust root and approved
   leaf certificate. Make the selection from trusted policy.
3. Accept a TCP connection on a dedicated listener and call
   `Approval::serve` on a blocking worker. Allow time for any user prompt in both
   the approval lifetime and the client and server deadlines. If the
   transport needs a short deadline, collect consent on the controller
   beforehand and bind it to that one provider and page.
   The approval is consumed even on connection failure. Apply network
   access controls and rate limits before accepting connections.
4. On the agent side, use `remote::request` with the connected socket,
   server name, server trust root, client identity and deadline. The TLS 1.3
   channel carries a fixed request and a one-byte result. It has no operation
   to request secrets, targets, screenshots, debug access or cookies.

The trusted driver receives a local grant. Keep the sign-in document private,
check the expected identity and dispose of the document before reporting
`SignedIn`. Never return session handles over this channel. Dropping the
operation revokes the driver's grant clones. A refusal or a lost response
can follow a side effect if the driver finished during revocation or expiry.
Check the actual session before authorizing another operation.

## Let the user fill a login

Use a `mediated` binding and a host-selected public HTTPS login page with
no embedded credentials, query or fragment. The page address can appear
in process listings and browser history. Prompt on the trusted desktop and
show the user the origin and `Mediator::instructions()`.

| Binding | Browser and preparation |
| --- | --- |
| `apple-passwords` | Safari on macOS with [Passwords AutoFill](https://support.apple.com/guide/safari/ibrwf71ba236/mac) enabled |
| `google-password-manager` | Chrome with an approved [Google Password Manager](https://support.google.com/chrome/answer/95606?hl=en) profile |
| `roboform` | Chrome or a dedicated Firefox profile with the [RoboForm extension](https://help.roboform.com/hc/en-us/articles/115005702767-How-to-log-in-to-a-site) installed and unlocked |

For example, the controller can use this driver with `Approval::serve`:

```rust
use canonic_connection_kit::credentials::{
    browser::{Browser, Url}, remote::Outcome, Grant, Mediator,
};
use std::time::Instant;

fn handoff(
    browser: &Browser<'_>, page: &Url, grant: Grant, principal: &str,
    deadline: Instant, confirm: impl FnOnce(Mediator, &Url) -> bool,
) -> Outcome {
    browser.open(&grant, principal, page, deadline, confirm)
        .map_or(Outcome::Denied, |()| Outcome::AwaitingUser)
}
```

A successful launch in this example returns `AwaitingUser`. The browser
does not report which extension filled the page. Where the service can
confirm sign-in, use `Browser::open_verified` with a `Verification` and a
trusted completion callback. Check a fresh, single-use transaction on
the service for this exact origin and attempt. Return the verified
identity or `None` while pending. Never accept page text, a screenshot or
the caller's identity claim as proof. An identity mismatch, expiry or
revocation prevents success. Sign-out and cleanup of the dedicated
profile belong to the host.
