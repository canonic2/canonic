# Development proxy receivers

Use this synthetic project to test forwarding to two independently healthy
Hub Compose services. The receivers accept `GET /callback` and `POST /webhook`.
Their responses identify the receiver and include SHA-256 digests of the raw
query, body and each `X-Fixture-Signature` header value. This lets a test compare
the envelope without printing its contents. Use synthetic requests and signing
values with this fixture. The callback returns 200. The webhook verifies the
synthetic HMAC over the original body and returns 202 for a valid signature.

For a standalone check, run `docker compose up --detach` from this directory.
The callback listens at `http://127.0.0.1:18081/callback` and the webhook at
`http://127.0.0.1:18082/webhook`. Run `node verify.mjs` to check both receivers.
Use `docker compose down` from the same directory to stop them.

For Hub integration, copy these files to the root of a disposable project and
register its checkout as a Hub workspace. `hub.yml` selects Docker Desktop's
`desktop-linux` context. Use your local Unix-socket Docker context in the copied
configuration if it has a different name. Run `hub process run receivers --detach`
from the registered workspace and use `hub process url` to inspect the
`receivers-callback` and `receivers-webhook` routes. Hub allocates the host ports.
Pass the complete callback and webhook URLs, including their paths, in that
order to `node verify.mjs` to check the selected routes. Stop the execution
through Hub when the check ends.

The Hub Proxy relay test
uses these receivers to verify stable HTTPS URLs across a change in both local
ports.

## Managed local acceptance

From `packages/hub/`, run the managed integration with Docker Desktop's
`desktop-linux` context, OpenSSL, Node and the locked controller dependencies
installed. The test creates its own PostgreSQL container, controller, TLS edge,
credential store and two Hub workspaces. It exercises the native OAuth consent
and callback, endpoint creation and retry, connector enrollment, signed webhook
forwarding, redacted delivery lookup and team-member revocation.

```sh
cargo nextest run --locked --test integration --run-ignored only hub_proxy_native_cli_reaches_the_managed_controller_and_edge
```

### Complete OAuth in Testrun

Start an isolated Testrun Chrome session. Run the interactive test from
`packages/hub/` and keep it running while you use the browser.

```sh
cargo test --locked --test integration hub_proxy_testrun_browser_completes_native_oauth -- --ignored --nocapture
```

Open the authorization URL printed by the test. Sign in as
`hub-owner@example.test`. After choosing **Send code**, read the code from the
printed fixture mailbox path. Enter it, choose **Continue**, then choose
**Allow** on the consent screen. Hub receives the loopback callback, lists the
fixture project with the saved authorization, and signs out. In the same
browser, open the device verification URL printed next, enter the fixture device
code, and choose **Continue** and **Allow**. The test checks project access and
sign-out for both authorizations. It waits up to three minutes for each consent.
Close the isolated browser when the run ends.

## Local provider acceptance

From `packages/hub/`, run the provider relay test with Docker Desktop's
`desktop-linux` context, Node and OpenSSL available.

```sh
cargo nextest run --locked --test integration --run-ignored only hub_proxy_relays_stripe_and_paypal_fixtures_with_compose_secrets
```

The test creates a disposable Hub project and workspace, starts the Compose
receivers, and sends locally signed Stripe and PayPal envelopes through the TLS
edge and connector. It uses a temporary PayPal signing key and a local-only
Compose overlay that supplies its public key. Each verified receipt matches an
exact redacted delivery record for the disposable workspace. The test runs
without Stripe or PayPal accounts.

## Provider sandbox acceptance

Use a dedicated Hub workspace and its public HTTPS gateway for the provider
sandboxes. Use the same fixture receivers with `compose.providers.yaml`. Save
the Stripe test endpoint signing secret as
`stripe_signing_secret` and the PayPal sandbox app's registered webhook ID as
`paypal_webhook_id` in a protected JSON file outside the checkout. Include the
keys for the providers you are testing. Keep the signing secret in the test
environment's secret store.

Copy `compose.providers.yaml` and `provider-receiver.mjs` into the attached
fixture checkout. In its `hub.yml`, add `PROXY_FIXTURE_CONFIG_FILE` to the
top-level `env` map with the absolute path to the JSON file. Set the
`receivers` group's `files` to `[compose.yaml, compose.providers.yaml]`. Hub
mounts the config as a Compose secret and applies the overlay to the webhook
receiver.

### Sign in to the hosted controller

Run these commands from the registered fixture checkout on the host that runs
the Testrun browser. `CONTROLLER_ORIGIN` is the hosted controller's HTTPS origin
and `WORKSPACE` is the local fixture workspace.

```sh
hub proxy login --controller CONTROLLER_ORIGIN --show-url
```

Open the printed authorization URL in an isolated Testrun Chrome session on
that host. Sign in using the test account's email, enter the code, choose
**Continue**, and then choose **Allow**. Wait for Hub to finish the sign-in
after the browser redirects to its loopback callback. List the projects and
use the dedicated test project's ID.

```sh
hub proxy projects --controller CONTROLLER_ORIGIN
hub process run receivers -w WORKSPACE --detach
hub proxy connect --controller CONTROLLER_ORIGIN --remote-project PROJECT_ID \
  -w WORKSPACE --grant GRANT_ID --service receivers-callback --service receivers-webhook
```

Choose a grant ID for the fixture and keep the connector running. For a private
CA, add `--controller-ca CONTROLLER_CA_PEM` to the `hub proxy` commands and
`--edge-ca EDGE_CA_PEM` to `hub proxy connect`. Use a browser that trusts the
controller's certificate chain.

### Send and verify sandbox events

Reserve `POST /webhook/stripe` and `POST /webhook/paypal` on the gateway and
assign them to `receivers-webhook`. Assign `GET /callback` to
`receivers-callback` for the browser flow. Register the generated public
webhook URLs in the provider sandboxes. Use a Stripe snapshot-event destination
and send a test-mode event. For PayPal, subscribe the sandbox app and perform a
sandbox transaction so the registered webhook ID matches the signature. Allow
the receiver HTTPS access to the PayPal sandbox certificate endpoint. [Stripe
webhook verification](https://docs.stripe.com/events/manage-webhook-endpoints#signature-errors)
[PayPal webhook verification](https://developer.paypal.com/api/rest/webhooks/rest/#message-verification)

A verified event returns 202 and logs its provider name and event ID. When it
arrives through Hub Proxy, the receipt also contains `delivery_id` from the
connector. Once the provider sandbox reports HTTP 202, get the receipt with
`hub process logs --execution EXECUTION_ID
--target receivers --service webhook` and save the single JSON object for the
event in a receipt file. Use the event ID from the provider sandbox and the
route ID, connector ID and workspace label from the intended route assignment.

```sh
node verify-provider-delivery.mjs --project PROJECT_ID --provider stripe --event EVENT_ID --route ROUTE_ID --connector GRANT_ID --workspace LABEL --receipt stripe-receipt.json
```

Run from this directory with Hub on `PATH` and an active controller sign-in.
Use the same `--controller` and `--controller-ca` options as the sign-in. Repeat with
`--provider paypal`, the PayPal event and its receipt. The verifier looks up
the exact delivery through Hub and emits its route, workspace and HTTP 202
result after checking the redacted record. The callback fixture separately
reports a digest of its original query string.

The focused tests check locally signed envelopes, including a fixture PayPal
public key, and verify that mismatched or unredacted delivery evidence fails.

```sh
node --test provider-receiver.test.mjs verify-provider-delivery.test.mjs
```
