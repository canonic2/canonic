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

## Manage endpoints and routes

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
hub proxy endpoint --remote-project project-1 create --name Callbacks --method GET --path /callback --request-id callback-1
hub proxy route --remote-project project-1 update route-1 --revision 1 --connector grant-1 --service receivers-callback
hub proxy deliveries --remote-project project-1 --query callback
```

The receiver and public response get an `X-Hub-Proxy-Delivery-Id` header. Use its
value as the deliveries query to find the matching redacted record.

## Connect the local workspace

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
hub proxy connect --remote-project project-1 -w acme --service receivers-callback --service receivers-webhook
```

Repeat `--service` to allow several routes. `--default-service` selects the
service used by routes that name only the connector, defaulting to the first
allowed service. The connector resolves the published local port on each delivery.

## Use the proxy through MCP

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
