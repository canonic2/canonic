# Hub-held MCP logins

When several agents use the same remote MCP server, each normally keeps its own
OAuth login. Servers that rotate refresh tokens then log the other agents out,
and a login nobody uses can expire. Hub can hold one login per server and
project instead. Agents keep an ordinary HTTP entry and log in with their own
login (`codex mcp login`, Claude Code's `/mcp`), but the entry points at Hub on
your machine. Hub holds the real login and keeps it refreshed. By default,
other agents running under your OS account reuse it without a separate login.
Agents never see the real tokens.

- [Move an existing server to a Hub-held login](#move-a-server-to-a-hub-held-login)
  or [declare a shared definition](#use-a-project-definition).
- [Log in through your agent](#log-in), then [check or revoke a login](#check-and-log-out).
- Use the [credential store notes](#credential-stores) if Hub cannot save a session.

## Credential stores

The login manager supports macOS, Linux and Windows.
Tokens are kept only in the operating system's credential store: the login
Keychain on macOS, Secret Service (GNOME Keyring or KWallet) on Linux, or
Credential Manager on Windows. Without a credential store, logins fail.
On Windows, an SSH logon can lack a credential store and report
`ERROR_NO_SUCH_LOGON_SESSION`. In that case, drain the manager with
`hub mcp auth manager drain`, then run `hub mcp auth headers` from a terminal
in the signed-in desktop session, and run your agents there too.
On Linux, the manager needs access to the user's D-Bus session and a Secret
Service provider. Start the helper and agents from that session. A locked store
leaves stored sessions temporarily unavailable until you unlock it.
Hub does not open an unlock prompt or create a collection from a headless Linux
session. Unlock the selected provider in its normal desktop session, then retry.
An interrupted token change can require login again; unlocking cannot make an
uncertain refresh token safe to reuse.

## Move a server to a Hub-held login

From the project folder, name the server you want to switch:

```sh
hub mcp auth setup acme
```

Hub shows one review and asks for confirmation. For a Hub definition, the
command updates its effective source and publishes that server by ID or
native alias. The review names every affected agent. For an unmanaged native
entry, it replaces the address and adds a headers helper in `.mcp.json`
(Claude Code) or `.codex/config.toml` (Codex):

```json
"acme": {
  "type": "http",
  "url": "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/https/mcp.example.com/mcp",
  "headersHelper": "hub mcp auth headers"
}
```

```toml
[mcp_servers.acme]
url = "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/https/mcp.example.com/mcp"
http_headers_helper = "hub mcp auth headers"
```

The address is the real server's address behind Hub's local port, with the
project's ID. It holds only public values, so the file can be committed. Tool
names and per-tool approvals stay the same because the key is unchanged. Every
clone and worktree of the project shares the login, and other projects get
their own.

The agent runs the headers helper before it talks to the server and before its
login. The helper starts Hub when it is not running and adds no header. Hub
checks the connecting process's OS account before sharing an existing login.

Other forms:

```sh
hub mcp auth setup                                   # choose one eligible remote server
hub mcp auth setup https://mcp.example.com/mcp --name acme --agent claude
hub mcp auth setup acme --scope user                 # the agents' user configuration
hub mcp auth setup acme --dry-run                    # show the review only
hub mcp auth setup acme --remove                     # use each agent's own login
```

With `--json`, or without a terminal, setup writes only when given `--yes`.
Use `--agent` to limit migration of unmanaged entries. A definition has one
owner for all of its configured agents. After applying, reload the affected
agents and follow the sign-in instruction if prompted. Hub-held mode needs
one login. Native mode needs a login in each affected agent.
Use `--agent-config` if the project's agent configuration uses a custom marker.

Project discovery uses the nearest ancestor with `.mcp.json`,
`.codex/config.toml`, `.hub/`, `.config/hub/config.yml` or `.git`, stopping
before the account home.
If none is found, it uses the current directory. Running from home requires
`--scope user` or an explicit `--project`. Use `--project /path/to/acme`
to select a project directly.

Agents run the helper as `hub`. In project files setup writes the plain
`hub`, so the agent must find it on its `PATH`; an agent started from the
desktop rather than a terminal may not see the directories your shell adds,
such as `~/.local/bin`. In your user configuration (`--scope user`) setup
writes the full path where it found `hub`. When `hub` is not on `PATH`, the
review says so.

If `~/.claude.json` or `~/.codex/config.toml` is a symbolic link, for example
one a dotfile manager created, setup refuses to change it. Run setup with
`--dry-run --json` to see the new entries, and apply them to the file the link
points to.

Setup leaves these entries as they are:

- **Servers that use an API key or token.** A static key has nothing to
  refresh, so the agent keeps sending it itself.
- **Claude Code servers with `"type": "sse"`.** Hub passes Streamable HTTP
  only.

Hub publishes its own definitions through the same ownership checks as
`hub setup`. If a generated entry was edited independently, setup refuses
before changing the source.

### Servers with their own OAuth app

An entry can name an OAuth app with an `oauth` client ID, as Slack entries do.
Setup moves it too and puts the client ID in the address
(`/p/<project-id>/c/<client-id>/https/...`). Hub logs in with that app through
its own callback, `http://127.0.0.1:4850/callback`, so the app must list that
address among its redirect URLs; the review reminds you. Apps from
`hub mcp app create`, including `--app-only`, list it. For another app, add
the callback in the provider's app settings first, or the provider's consent
page refuses the login. The entry keeps its callback settings, and `--remove`
restores the original entry.

To keep a Slack workspace's login to one project, without a Hub project:

```sh
hub mcp app create slack --app-only   # prints the .mcp.json entry
# add the entry to the project's .mcp.json, then in that project:
hub mcp auth setup slack-acme
```

Then log in through `/mcp`. Another project that uses the same app gets its own
login when you run setup there.

## Use a project definition

Use `hub mcp auth setup acme` for a server defined in `.hub/mcp/acme.yml`.
Hub edits the connection in the layer that supplies it and publishes the
selected server. Use `hub mcp auth setup acme --remove` to switch back to
native login. Repeating setup with the same owner keeps its login identity.
Switching to native leaves the Hub-held session in the credential store.

To declare a particular shared credential ID in a definition:

```yaml
schema_version: 1
connection:
  transport: http
  url: https://mcp.example.com/mcp
  auth:
    owner: hub
    method: oauth
    credential:
      scope: project
      id: 3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913
```

```sh
hub setup --dry-run
hub setup
```

Claude Code and Codex receive the entry shown above. Other agents receive a
stdio entry that runs `hub mcp auth relay` with the same address, and reuse a
login made from Claude Code or Codex; see
[agents without a headers helper](#agents-without-a-headers-helper).

`credential.id` is a public, stable lowercase UUID that selects this server's
project login. Replace the example with your own ID and commit the definition:
every clone and worktree then publishes the same login address. To keep an
existing login, use the UUID already in its `/p/<project-id>/` address.
Different IDs keep logins separate even for the same server and OAuth client.
The field is allowed only with `credential.scope: project`; user scope shares
one login across projects and takes no ID.

Without an explicit ID, `hub setup` reuses the IDs in the checkout's native
entries and private receipts. A linked Hub workspace instead inherits its main
project's default, including when its own receipt has a different ID. If the
main project has no default, set `credential.id` or publish from main first.
Independent clones without an explicit ID must carry the committed native
entry to share the login.

If a committed native entry and an older local receipt disagree, set the
desired `credential.id`, review `hub setup --dry-run --adopt`, then run
`hub setup --adopt`. Hub can reconcile drift in just the project ID; unrelated
native edits still refuse publication. Changing the ID selects a different
login and does not transfer tokens or log out the previous one.

A definition may name a preregistered OAuth `client_id`, such as the Slack app
`hub mcp app create` makes. Hub then logs in with that app, and the entry's
address names its client (`/p/<project-id>/c/<client-id>/https/...`). This
works because the apps Hub creates list Hub's callback,
`http://127.0.0.1:4850/callback`, among their redirect addresses; run
`hub mcp app create` again for an app created by an earlier Hub version.
For an app configured outside Hub, register Hub's callback with the provider
before publishing a Hub-owned definition with its `client_id`. Callback settings
in that definition describe the agents' callbacks and do not change Hub's
callback.

Hub-owned definitions currently refuse explicit OAuth `scopes` and public
`headers`. Hub discovers scopes from the server's OAuth metadata and forwards
headers sent by the agent.
[Set up Hub and your agents](agent-configuration.md) describes definitions, agent
selection and publication.

Setup refuses conflicting native entries. A dry run writes nothing. Setup
starts neither a login nor a credential manager.

## Log in

Log in the way you log in to any HTTP server in your agent:

```sh
codex mcp login acme
```

In Claude Code, run `/mcp`, select the server and choose **Authenticate**.

The first login opens the server's own consent page in your browser. After you
approve it, the agent finishes its login as usual. Hub keeps that login for the
project: another agent, or the same agent in another checkout, connects without
its own login. Reconnect the server or restart an agent that already showed it
as unauthenticated so it tries the connection again.

Once you're logged in, Hub keeps the login refreshed, so agents connect
without a consent page. A new login is needed only when the login ends, for
example when you revoke Hub's access at the provider, or when the server asks
for more access than you granted. Your agents then report that the server needs
authentication, and the next login requests the extra access.

Only programs running under your own account can log in through Hub: logins
from another account on the same machine are refused.

### Agents without a headers helper

Antigravity CLI, Gemini CLI, Cursor, Windsurf and other agents whose MCP
settings have no headers helper can't start Hub before they connect. For a
Hub-owned definition, `hub setup` gives them a stdio entry instead, which
runs Hub's relay with the same address:

```json
"acme": {
  "command": "hub",
  "args": ["mcp", "auth", "relay", "http://127.0.0.1:4850/p/3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913/https/mcp.example.com/mcp"]
}
```

Antigravity CLI can reuse an existing Hub login over this stdio connection.
Select Hub-managed authentication for that server. Its own native OAuth
callback cannot substitute for Hub's loopback callback.

The agent starts the relay with its session. The relay starts Hub if it isn't
running, checks that Hub holds the port, and passes the agent's MCP messages
to Hub. These agents don't log in through Hub. Log in once from Claude Code or
Codex, as above, and the relayed agents reuse that login. Until then, and in
native session mode, each request fails with a message saying how to log in.
Restart the agent or reconnect the server after logging in.

GitHub Copilot CLI reads Claude Code's project file, `.mcp.json`, and needs
the relay entry there. Setup refuses to set up both agents in one project for
a Hub-held login; select one of them.

### Require a native login in each agent

To give each agent its own local OAuth grant, set `session_mode: native` in
`~/.hub/settings.yml`:

```yaml
schema_version: 1
mcp_auth:
  session_mode: native
```

Each agent then uses its normal login command once. Hub reuses the remote
login without another provider consent page, and issues separate local tokens
that agents can refresh or revoke independently. The default is
`session_mode: shared`. Either value can also be set under a server's URL in
`mcp_auth.servers`. Restart the manager after changing this setting with
`hub mcp auth manager stop`; if it is busy, use `hub mcp auth manager drain`.

Both modes support native OAuth login. Shared mode also accepts requests with
no local token from your OS account; an explicitly supplied invalid token is
still rejected. Other accounts and connections whose owner cannot be verified
cannot reuse the shared login. `hub mcp auth logout` ends the shared remote
login for every agent; an agent's native logout revokes only its local grant.
In shared mode that agent can reconnect without a token while the remote
login remains available.

An agent that previously logged in may still send its own local token. If
`hub mcp auth logout` or a revoked provider login ends that grant, a later
login through another agent does not restore the old token. The first agent
must authenticate again through its native login (reusing Hub's current
remote login without consent), or clear its saved local login using the
agent's logout command and reconnect without a token. Hub cannot clear an
agent's credential storage. Shared access applies to connections that send
no local credentials; rejected credentials never fall back to it.

## Check and log out

```sh
hub mcp auth list          # one page of Hub-held logins and their refresh times
hub mcp auth show acme     # one login in detail
hub mcp auth logout acme   # delete the login and revoke its tokens
```

`list` and `show` include the account name supplied by the provider at login.
Hub uses the token response's `name`, `preferred_username`, `email` or `sub`,
or looks up those fields at the provider's advertised UserInfo endpoint.
Providers that supply no usable account label display `-`; log in again to
populate a label for an older login. Labels describe the login and do not
control which agents can use it.

The agent entries stay after `logout`; the next request asks the agent to log
in again.

A login in the state `waiting for the credential store` cannot be used until Hub
can read its tokens, so its tools can disappear from your agent. `show` prints
the store's error and what to do about it. On macOS the error names the failed
Keychain operation and its status number, which `security error <number>`
explains. Hub retries every 30 seconds. Unlock the credential store if it is
locked. If the error stays, run `hub mcp auth logout <server>` and log in again
through your agent. Include the error when you report the problem: it contains
no token or Keychain item name.

## Refresh, logout and port settings

The manager refreshes each login when 20% of its access token's lifetime
remains, whether or not an agent is running, and logs out a login unused for 90
days. Change either, or the local port, in `~/.hub/settings.yml`:

```yaml
schema_version: 1
mcp_auth:
  port: 4850
  session_mode: shared
  refresh_remaining: 20%
  logout_after: 90d
  servers:
    https://mcp.example.com/mcp:
      refresh_remaining: 30%
      idle_refresh: 30d     # refresh at least this often
```

Durations use `d`, `h`, `m` or `s`. Unknown settings are refused. After changing
the port, rerun `hub setup` to update workspace-routed HTTP MCP entries in your
agent configuration. Committed Hub-managed OAuth entries use port 4850 and
need local entries with the new port.

## The manager

After an update, a newer headers helper can replace a compatible credential
manager in the background. The listener and existing MCP streams stay in one
transport process; the replacement takes over credentials, refresh, local grants
and logout. You keep the same login and server address. The helper keeps its
10-second deadline while the handover proceeds separately.

Pending browser consent finishes before replacement. A login waits for its
browser with no time limit, so a consent page you closed keeps the current
manager running and `stop` refusing. Run `hub mcp auth manager drain` to abandon
it. At most 16 logins wait at once: a newer one ends the one that has waited
longest, and its agent must start the login again.

Changes to resident network
or peer-checking code, and managers predating live handover, need natural
retirement or `hub mcp auth manager stop`/`drain`. Stop refuses while requests or
pending logins still need the manager; drain closes active streams. A lost
refresh response or failed token publication can require login
again because Hub cannot safely reuse a possibly consumed refresh token.

The manager starts on demand: when an agent runs the headers helper, or a
command needs it. It runs outside your terminal and agents, so stopping them
does not stop it, and it keeps running while any login is stored. It does not
start when you log in to your computer: the first agent that connects starts it.

```sh
hub mcp auth manager status   # whether it runs and how many logins it holds
hub mcp auth manager stop     # stop it unless pending login or active work needs it
hub mcp auth manager drain    # close passthrough streams and stop
```

Status also reports the latest handover outcome or an incompatible resident
transport. Inspection does not start a manager or request an update.

Its log is `~/.hub/logs/manager.log`. If the manager stops while Claude Code is
running, its next request starts it again. Codex does not run the helper again
on its own: restart the Codex session, or run `codex mcp login <server>`.

If another program already uses port 4850, the helper fails and the agent
reports that the server is unavailable; free the port or set `mcp_auth.port`.

On macOS, Keychain asks whether `hub` may read its items. Choose **Always
Allow** to keep that permission when you update Hub.
Unlock the login Keychain before retrying a logout that failed while it was
locked. Logout can clear leftover parts of the selected session even if Hub
cannot read the old token data.
