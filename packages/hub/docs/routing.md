# Browser routes and the gateway

Use the direct loopback address for a service that declares a port. When
you need a stable browser origin across restarts, add a route through the
project’s optional gateway. The gateway listens on `127.0.0.1`.

- [Enable the gateway](#enable-the-gateway) and [route a service](#route-a-service).
- [Open a Workbench lens](#workbench-lenses) or
  [check why a route is unavailable](#route-states-and-errors).
- To expose a route over public HTTPS, use the separate
  [hosted development proxy](proxy.md).

## Enable the gateway

```sh
hub process gateway enable
hub process gateway status
```

Each project has its own gateway and port. Without `--port`, `enable` listens on
the project's saved port, or, the first time, on the first free port from 4780
upward (it tries 32), and saves it in project state, so the project's browser
URLs keep their port. Another project's gateway holds its port by listening on
it, so a second project picks the next free one. Use `--port PORT` to choose one
yourself.

Hub binds the port before saving the setting, and a refused bind changes
nothing. An occupied explicit or saved port fails with `gateway_port_occupied`;
Hub never stops or replaces the occupant, even another project's gateway. A
restarted manager rebinds the saved port; if that fails, `process gateway status` shows
the error and the setting stays. Run `enable` again to retry, or pass `--port` to
choose another port.

`hub process gateway disable` closes the listener and forgets the setting. Workspaces keep
running and their direct endpoints keep working. The gateway uses plain HTTP; it
does not install certificates or bind privileged ports.

## Route a service

Add `route` to a process service or Compose group, naming one of its own ports.
The service needs explicit readiness:

```yaml
version: 2
services:
  web:
    kind: process
    command: [node, server.mjs]
    ports:
      WEB_PORT: {protocol: tcp}
    ready:
      http: {url: "http://127.0.0.1:${hub.ports.WEB_PORT}/"}
    route: {port: WEB_PORT}
```

Here `server.mjs` must read `WEB_PORT`, listen on loopback and return a
successful HTTP response at `/`. If you used
[the preview tutorial](run-a-service.md#2-declare-the-service), add
`route: {port: PREVIEW_PORT}` to its `preview` entry and use that target
in place of `web` below.

A routed service ID must be a DNS label: at most 63 characters, not ending in a
hyphen. The browser host is `SERVICE.sTOKEN.localhost`, where `TOKEN` is the
first 12 hex digits of the workspace ID. The name stays the same for the
workspace's lifetime while the upstream port can change between runs.

If a previous execution is still serving the target, stop it before
starting this configuration. With the project gateway enabled, start the
target in one terminal.

```sh
hub process run web -w feature
```

Once the service is ready, use another terminal in the same project to
look up the URL.

```sh
hub process url -w feature
```

Open the gateway URL shown for the route. Press Ctrl+C in the first
terminal when you’re done with the example.

`process url` returns the workspace's verified direct port addresses and, for
each route, its host, state, `direct_url` and `gateway_url`. It uses
`[::1]:PORT` for IPv6-only listeners. Docker wildcard publications use the
loopback address for the verified address family. `gateway_url` is present
only while this manager's gateway listens and the route is published. Direct
URLs never depend on the gateway. `hub status` shows each route's saved record: host, port name,
upstream and stored state. `hub process url` reports a previously published
route as `suspended` if its endpoint or dependencies lose readiness or the
gateway worker cannot serve that route. A ready direct URL remains available
when only the gateway route is unavailable.

A service that is too busy to answer its readiness check in time keeps its
route, as long as it still listens on its port. If its answers stay late for the
whole readiness timeout (`timeout_ms`), Hub suspends the route until it answers
again.

Browsers resolve `*.localhost` to loopback themselves. Command-line clients may
not; send the host explicitly, for example
`curl -H 'Host: web.s0123456789ab.localhost:4780' http://127.0.0.1:4780/`.

## Workbench lenses

Workbench URL lenses can follow a routed service in the workspace containing the
space's root. In `workbench.yaml`, declare:

```yaml
implementations:
  dev:
    kind: url
    base: hub://web
```

Append a base path when needed, such as `hub://web/app`. Start the workspace with
`hub process run web --detach`, then refresh Workbench after a restart to pick up the allocated
port. Workbench reads `hub process url --json` from the space root in trusted
workspaces and requires a published route; the gateway is optional. Hub owns
startup, so omit Workbench's `start` setting on this lens. Workbench's own
configuration reference describes `implementations` in full.

## Route states and errors

| Route state | Meaning |
| --- | --- |
| `pending` | The generation is starting; requests receive 503 |
| `published` | The service and every dependency in its closure are ready and the endpoint is verified |
| `suspended` | The endpoint, a dependency or the gateway route is unavailable after publication |
| `withdrawn` | Stop, failure or reconciliation of interrupted work removed the route; requests receive 404 |

Gateway responses carry an `X-Hub-Gateway` header and a one-line body with a
stable code: `route_unknown` (404), `route_unavailable` (503),
`upstream_unreachable` (502), `request_invalid` (400),
`request_head_too_large` (431) and `gateway_capacity` (503). A request for an
unknown or stopped route is never sent to another workspace.

Stopping a workspace withdraws its routes when the stop is accepted, before its
ports are released, and closes its proxied connections. After unexpected manager loss, a restarted manager
starts with no routes and stops the old generations itself as it reconciles the
previous manager's work; nothing needs to be run. Their host names return 404
until a new generation publishes. URLs are listed only for freshly verified live
routes.

Supported planned handover on macOS keeps the listener, active HTTP streams,
WebSockets and buffered bytes in place while the successor takes control of the
same routes. Ordinary manager failure still closes the gateway and reconciles
its work. A newer compatible Hub release negotiates this before admitting a
change; unsupported transfers defer and `hub manager status` reports the blocker.
During the inspection pause, new connections verify the original guard's listener
ownership before forwarding request bytes. Unverifiable or rebound endpoints
return 503 and URL discovery reports the route as suspended while verification
fails. Existing streams keep flowing. Published Compose routes defer live
handover before the gateway changes its ownership checks. Losing the gateway
worker closes its connections and requires ordinary recovery rather than live
stream adoption.

## Requests, streaming and WebSockets

The gateway reads at most 64 KiB of request head, which must arrive within ten
seconds, forwards one request per
client connection with `Connection: close`, and copies bodies in both directions
without buffering them. Streaming responses, server-sent events and large
downloads pass through as they are produced. Upgrade requests, such as WebSocket
and HMR connections, are forwarded with their handshake headers and then spliced.
At most 256 client connections are open at once.

The original `Host` header is kept. `X-Forwarded-Host`, `X-Forwarded-Proto: http`
and `X-Forwarded-For` replace any client-supplied values. Absolute-form targets,
duplicate `Host` headers, folded headers and ambiguous body framing are refused.

## Application settings

Applications must use the allocated port, bind `127.0.0.1` exactly and fail rather
than move to another port. Build absolute URLs, redirects and callback URLs from
the request's `Host` header or the gateway URL, not a fixed `localhost:3000`.

- Each workspace's routes form their own site (`sTOKEN.localhost`), so host-only
  cookies and same-site rules separate workspaces. Do not set a cookie `Domain`
  that spans workspaces.
- Allow the workspace origin in CORS and OAuth callback settings. Cross-workspace
  requests are cross-site and do not carry another workspace's cookies.
- For Vite, pass `--host 127.0.0.1 --port ${hub.ports.WEB_PORT} --strictPort`.
  Its default allowed hosts include `.localhost` names, and its HMR client
  connects back through the page's own host.
- Raw TCP clients, databases and other non-HTTP protocols use direct endpoints.

Different host names separate origins but are not a complete security boundary
between hostile pages.

## Project-owned Traefik

A project can run its own Traefik as a Compose group and route it like any other
service. Publish its entry point on an allocated port and use Traefik's file
provider with a checkout-relative read-only bind mount. Traefik's Docker provider
needs a Docker socket opt-in and can discover resources outside the workspace.
The file provider keeps route discovery within the project's configuration.

```yaml
# hub.yml excerpt; api is a ready-checked service declared beside edge
services:
  edge:
    kind: compose
    docker_context: desktop-linux
    files: [compose.yaml]
    depends_on: {api: ready}
    ports:
      EDGE_PORT: {protocol: tcp}
    ready: {compose: healthy}
    route: {port: EDGE_PORT}
```

```yaml
# compose.yaml
services:
  edge:
    image: traefik:v3.7.15
    command:
      - --entrypoints.web.address=:8080
      - --providers.file.directory=/etc/acme/traefik
      - --ping=true
      - --ping.entrypoint=web
    environment:
      API_PORT: "${API_PORT}"
    ports: ["127.0.0.1:${EDGE_PORT}:8080"]
    volumes:
      - type: bind
        source: ./traefik
        target: /etc/acme/traefik
        read_only: true
        bind: {create_host_path: false}
    healthcheck:
      test: [CMD, traefik, healthcheck, --ping, --ping.entrypoint=web, --entrypoints.web.address=:8080]
      interval: 1s
      retries: 30
```

Routers can reach the group's other containers by service name on the workspace's
own Compose network. Each workspace runs its own Traefik with its own router and
service names, so workspaces never share discovery. Traefik's file provider can
read container environment values through Go templates such as
`{{ env "API_PORT" }}`.

On Docker Desktop, `host.docker.internal` reaches native services that listen
only on `127.0.0.1`, without widening their binding. This also means any
container on that backend can connect to host loopback ports; loopback binding
does not hide native services from containers. Other engines may need different
host-gateway settings; Hub does not widen bindings to make them work.

## Existing proxies and HTTPS

Hub does not change a Traefik or other proxy you already run, and it does not
replace a listener it does not own. Point an existing proxy at the direct URLs
from `hub process url` yourself, keeping in mind that direct ports change on restart.
Certificate installation and HTTPS routes are not provided; ordinary startup
never changes a trust store.
