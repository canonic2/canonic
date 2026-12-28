# Hosted development proxy

Hub Proxy forwards public HTTPS requests to named routes in one of your Hub
workspaces. A controller project owns the public gateway. Hub manages the local
service and its port. The local workspace runtime is verified on macOS.
For browser access on your own machine, see [local browser routes](routing.md).

The CLI requires TLS 1.3 with X25519MLKEM768 hybrid key exchange for HTTPS
connections to the controller and edge. If you run your own proxy, enable that
group at each TLS terminator. A custom CA changes certificate trust only.

## Sign in and choose a hosted project

Sign in to Canonic with `hub proxy login`. Hub opens a browser, or prints a
device code with `--device`. Use `--show-url` to print the sign-in address
instead of opening a browser. Login and connector credentials use the operating
system credential store. `hub proxy logout` revokes the saved controller login.

List your hosted projects with `hub proxy projects`, then select one explicitly
with `--remote-project`. `hub proxy status` shows its subscription, gateway,
endpoints, routes and connectors. The local `--project` selects a Hub project.

```sh
hub proxy projects
hub proxy status --remote-project project-1
```

Use `--controller https://controller.example.com` on each command for a self-hosted
controller. Loopback HTTP also works for local development. `--controller-ca`
selects a private controller trust root and `--edge-ca` trusts a private edge.

## Receive a private webhook

Use the Unix CLI and a hostname you control. Have your operator verify the
hostname and bind it to your project, grant ID and one named Hub service.
Keep DNS, certificate issuance and the private key under your control. Use a
dedicated certificate and DNS validation. Restrict issuance to your own CA
account and DNS validation with CAA records supported by that CA. Keep the
private key outside the checkout, readable only by your user.

Save this JSON locally as `private.json`. Replace the example values with
your hostname, exact route and absolute paths to the PEM chain and key.

```json
{
  "hostname": "hooks.example.com",
  "method": "POST",
  "path": "/events",
  "certificate": "/home/acme/tls/chain.pem",
  "key": "/home/acme/tls/key.pem"
}
```

Start the local service. Check its route with `hub process url -w acme`.
Run the connector in the foreground and leave it running.

```sh
hub proxy connect --remote-project project-1 -w acme --grant gr_events --service receivers-webhook --private-config private.json
```

Send a test event to `https://hooks.example.com/events` from a sender that
verifies the hostname, supports TLS 1.3 and HTTP/1.1, and sends a known
content length. One connection carries one request up to 2 MiB. There is
one active connection per grant. A busy or disconnected route closes the
connection. Check your receiver for the event. Stop Hub to disconnect and
restart it after certificate renewal. Send the handshake and request within
five seconds. Hub reconnects on temporary transport errors and busy slots.
Check the grant, certificate and protocol if the command stops.

The sender's HTTPS session ends in the local Hub process. Hub passes HTTP
to the selected local service. The relay sees connection information such
as IP addresses, hostname, timing and volume. It maintains project, grant
and service settings. Private traffic produces no hosted delivery history.
Your receiver, sender and their logs have separate retention policies.

An unrecognized hostname, expired certificate or incorrect route can close
the connection without an HTTP reply. Check the DNS binding, certificate
chain and exact method and path. Private mode never retries through the
HTTP relay.

## Manage self-hosted HTTP endpoints and routes

The remaining examples use a self-hosted HTTP relay. Its operator terminates
HTTPS and can read request and response content. Choose that controller
explicitly with `--controller` for every command, including login.

Manage endpoints with `hub proxy endpoint create`, `rename`, `pause`, `resume`
and `delete`. Manage exact HTTP method/path routes with `hub proxy route create`,
`update` and `delete`. Creates require a stable `--request-id` for retries. Edits
and deletions require the current `--revision` from status. Deleting an endpoint
also deletes its routes. Pausing an endpoint preserves each route's own setting.
Pass `--enabled false` to `hub proxy route update` to pause one route, or
`--enabled true` with its new revision to resume it. `--unassign` removes the
route's connector.

Request IDs accept 1 to 128 ASCII letters, digits, hyphens or underscores. Reuse
the same ID and parameters when retrying creation. A revision conflict returns
the current resource for inspection before retrying.

```sh
hub proxy endpoint --controller https://controller.example.com --remote-project project-1 create --name Callbacks --method GET --path /callback --request-id callback-1
hub proxy route --controller https://controller.example.com --remote-project project-1 update route-1 --revision 1 --connector grant-1 --service receivers-callback
hub proxy deliveries --controller https://controller.example.com --remote-project project-1 --query callback
```

The receiver and public response get an `X-Hub-Proxy-Delivery-Id` header. Use its
value as the deliveries query to find the matching redacted record.

## Connect to a self-hosted HTTP relay

On Unix, attach a running local workspace with `hub proxy connect` and explicit
`--remote-project`, `--workspace` and one or more `--service` names from
`hub process url`. The connector runs in the foreground. Assign a route using
`hub proxy route update --connector GRANT --service SERVICE --revision REVISION`.
Stop the foreground command to disconnect, or permanently revoke its grant with
`hub proxy revoke GRANT --remote-project PROJECT --revision REVISION`.
Owners and admins may revoke connectors in their project. Developers may revoke
their own connectors. A revoked grant needs a replacement ID to reconnect: pass
a new one with `hub proxy connect --grant ID`. To change the services an
existing grant allows, pass its ID with `--grant` and its current revision with
`--grant-revision`.

```sh
hub proxy connect --controller https://controller.example.com --remote-project project-1 -w acme --service receivers-callback --service receivers-webhook
```

Repeat `--service` to allow several routes. `--default-service` selects the
service used by routes that name only the connector, defaulting to the first
allowed service. The connector resolves the published local port on each delivery.

## Use the proxy through MCP

Private connectors require the foreground CLI. MCP does not take a local
TLS key. The HTTP connection and delivery operations below apply to
self-hosted HTTP relays.

The Hub MCP tools expose the same endpoint and route operations using
`proxy_endpoint_*` and `proxy_route_*`, plus `proxy_connector_revoke` and
`proxy_logout`. `proxy_login` returns a terminal command for the user to approve
browser or device login. On Unix, `proxy_connect` takes the explicit local
`workspace` and allowed `services`. Its worker belongs to the MCP connection and
stops when that connection closes. Use `proxy_disconnect` with its returned
`connection_id` to stop it earlier. `proxy_status` shows remote readiness and
`proxy_deliveries` reads redacted results.

The dashboard manages endpoints, routes, assignments and connector revocation.
Local processes and attachment run on the developer's machine through Hub.
Canonic's remote MCP server exposes project-scoped endpoint and route mutations,
delivery reads and connector revocation through the same authorization checks.
