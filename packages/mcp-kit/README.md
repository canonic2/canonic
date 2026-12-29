# MCP Kit

Model Context Protocol servers in Rust.

`canonic-mcp-kit` lets a Rust program expose tools, resources and bundled workflows
to an MCP host. Your program supplies the content and decides what tools may
do. The library handles protocol messages, validation and request lifetimes,
with ready-to-use stdio and Streamable HTTP drivers or a core you can drive
from your own runtime.

## Add the library

The `authorization-server` feature requires ML-DSA-65 by default for
enterprise identity assertions and `private_key_jwt` client authentication.
Use RFC 9964 AKP public keys. For interoperability, explicitly allow RS256
or ES256 in `TrustedIssuer::algorithms` or
`AuthorizationServerOptions::client_assertion_algorithms`, respectively.
The `ml-dsa` feature remains an alias for `authorization-server`. Exhaustive
matches must handle `SigningAlgorithm::MlDsa65`.

The library is published on crates.io as `canonic-mcp-kit`. You need Rust
1.102 or newer. Until Rust 1.102 reaches the stable channel, build with a nightly
toolchain; `nightly-2026-11-09` is known to work on macOS, Linux and Windows.

On Windows, full protection of the
[standard streams](docs/guides/stdio.md#protect-the-standard-streams) needs the
`worker-process` feature, which brings in Supervisor Kit.

```sh
cargo add canonic-mcp-kit serde_json
```

## Try an example

Clone the repository and run the bundled example:

```sh
git clone --depth 1 https://github.com/canonic2/canonic.git
cd canonic/packages/mcp-kit
cargo run --locked --example skills
```

It serves an `acme_status` tool and a status workflow with supporting files.
Paste this JSON-RPC request as one line on stdin:

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"acme_status","_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
```

The server replies with a complete tool result containing the text `running`.
Close stdin to stop it. After dependencies are acquired, the example needs no
network access; its workflow files are embedded in the executable.

See the [example source](examples/skills.rs), or follow the
[quick start](docs/getting-started.md) to build your own server.

## Highlights

- [Register a typed tool](docs/guides/router.md) with the `typed-tools`
  feature to derive argument and result schemas and inject server-owned services.
- **Tools and content:** validated argument/result schemas, resources, templates,
  prompts, skills and optional MCP Apps.
- **User interaction:** confirmation, structured input and URL consent, with
  host capability checks and questions retained until answered or cancelled.
- **Request handling:** worker lanes, ordering, cancellation, deadlines, progress
  and optional Tasks.
- **Implementation updates:** opt-in stable frontends with Supervisor Kit cutover,
  native adapter hooks and explicit resource holds; see [worker replacement](docs/guides/worker-replacement.md).
  [Draining generations](docs/guides/draining-generations.md) allow future calls
  to use a successor while earlier workflows retain their original process.
- **Transport choice:** shared stdio and HTTP drivers, or an I/O-free core for
  your own transport and scheduler.
- **HTTP access control:** bearer-token validation hooks and an optional embedded
  authorization server with optional [SQLite grant storage](docs/guides/authorization-server.md#storage).
  Without authentication, bind loopback.

## Resources and skills

Use resources for content a host can retrieve by URI, such as a guide or a
generated report. Templates describe addresses the host can fill in, such as
`acme://reports/{id}`. Your resolver supplies the bytes and checks access.
See [publishing resources](docs/guides/resources.md).

Skills add discoverable workflows and complete manifests over those resources.
Supply `SKILL.md` and its supporting files, then enable the skill catalog and
modern protocol support. The library validates their metadata, derives digests
from the exact bytes and serves the bundle. For content generated on request,
publish a dynamic skill: your handler serves its files, and the library checks
that each served `SKILL.md` matches the published metadata. See
[publishing skills](docs/guides/skills.md).

## Protocol and runtime support

The default configuration supports `2025-06-18` and `2025-11-25` through the
initialization handshake. Explicit modern configuration adds `2026-07-28`,
including discovery, per-request client context and cache hints. Set
`SessionOptions::legacy_protocols` to `false` with modern support enabled to
serve only `2026-07-28`; the HTTP driver selects this profile automatically.
Skills discovery uses the modern path; legacy clients can read the bundled
files as ordinary resources.

The shared transports are newline-delimited JSON-RPC over stdio and, with the
`http-server` feature, Streamable HTTP for `2026-07-28` only. Enable `tower`
to mount a service in a Tokio application. For another transport, drive
the core directly and own its scheduling and connection lifetime. The `http` exchange checks HTTP
requests for your own server. See [driving the session](docs/guides/session.md)
and [serving over HTTP](docs/guides/http.md).

Your program owns tool authority, resource access and continuation-state
validation. Hosts own skill activation, approval and presentation. Reading a
bundled file never executes it, and a confirmation response never grants
authority by itself.

## Documentation

- [Quick start](docs/getting-started.md) builds a server with one tool.
- [Test a server in memory](docs/guides/testing.md) shows how to send requests
  and observe replies without redirecting the standard streams.
- [Stdio](docs/guides/stdio.md) and [HTTP](docs/guides/http.md) show how to run a
  driver and configure request handling.
- [Authorization](docs/guides/authorization.md) shows how to protect HTTP access
  with a token verifier or the
  [embedded authorization server](docs/guides/authorization-server.md).
- [Resources](docs/guides/resources.md), [skills](docs/guides/skills.md) and
  [MCP Apps](docs/guides/apps.md) show how to publish content and workflows.
- [API map](docs/reference/api.md) and [errors](docs/reference/errors.md) list
  types, limits and recovery paths.

The [full guide index](docs/README.md) groups all the guides, including schemas,
pagination, prompts, Tasks and user interaction.

## Development

[Development](DEVELOPMENT.md) covers building from source, individual checks and
test tooling.

## License

`canonic-mcp-kit` is subject to the [Canonic Proprietary License](LICENSE).
Third-party components keep their own licenses.
