# MCP app creation

`hub mcp app create slack` guides Slack app creation for a Hub project.
It validates a reviewed manifest, creates or resumes the same app, verifies its
saved settings and writes the selected project's MCP source and Claude output.
It can then start Claude's native OAuth flow. It makes no model calls.
With `--app-only` it creates the app and prints its MCP configuration instead;
see [Create the app only](#create-the-app-only).

- [Review and publish to Claude Code](#run-and-review) for the full project setup.
- [Resume or recover an existing app](#resume-and-recovery) to keep its app ID
  and callback.

## Prerequisites

- An interactive terminal for approval and hidden token entry. Preview works
  without a terminal, Claude Code or a configuration token.
- Claude Code 2.1.231 or later, exposing public OAuth client settings and
  `claude mcp login`. Pass `--claude-bin PATH` to `hub mcp app create slack` for another binary.
- A Hub project in which you set up Claude Code with `hub setup --agent claude`,
  which also creates `.hub/config.yml` when the project has none; see
  [Agent configuration](agent-configuration.md).
- Permission to create an app in the intended Slack workspace, with a Slack
  app configuration access token generated from the Slack app management page.
  Hub explains acquisition before requesting hidden input.

`.hub/config.yml` is separate from the project configuration in `hub.yml`:

```yaml
schema_version: 1
```

## Run and review

From the project, run `hub mcp app create slack` to review and create an app.
Use `--project /path/to/acme` to select another project. Hub defaults to a name
and server key derived from the project folder, `read-search` access, and
publication to Claude Code. Pass `--name`, `--server-key` or `--preset collaborate`
to change those choices. Both presets cover private conversations and DMs
available to the authorizing user. Collaborate also grants write access.

To prepare the review from an agent or script, run:

```sh
hub mcp app create slack --project /path/to/acme --dry-run --json
```

The MCP tool `mcp_app_create_preview` returns the same review and terminal command.
Add `--details` or set `details: true` to inspect OAuth scopes, redirect URLs
and the publication inventory. For a new app, the terminal review chooses its
callback port. Run the returned command in your terminal, approve the review
and enter the Slack configuration access token at the hidden prompt. Use the
token for the intended Slack workspace. Esc or Ctrl-C cancels before creation.
If Slack rejects the token, Hub asks for a new one and retains the review.

Before confirmation, Hub checks the proposed definition against the selected
agents and their existing configuration. A known ownership, capability or
destination conflict stops before app creation. The review shows the app,
Slack access, the callback, and the project and publication changes. A new app's client ID is
provisional during this check; the placeholder is never written to the source
or agent files.
Confirmation creates the app with PKCE and MCP enabled. Besides the project
callback, the app registers the redirect URLs that Claude Desktop, claude.ai,
Codex, Cursor, VS Code and Gemini CLI send, so the app's client ID also signs
in from those agents when they are configured with it.
Resuming an existing app adds missing redirect URLs and keeps URLs added in
Slack settings. Cancellation before
creation creates no app and publishes no MCP configuration.

The definition at `.hub/mcp/<server-key>.yml` contains the public OAuth
client settings; an existing definition keeps its other settings and its login
owner. Claude's generated entry lives in `.mcp.json`. Hub records that it owns
the entry in private `.hub/local/agent-config/`; unrelated native entries and
settings survive publication. Final publication checks ownership and source
inputs again; conflicts introduced after the review can still stop it. The app
checkpoint provides its recovery route. Checkpoints and the writer lease also
live under private, ignored `.hub/local/` state. Secrets are never saved there.

After configuration, reload Claude Code and sign in to the named server from
`/mcp`, or choose to start native OAuth immediately. `--no-browser` uses Claude's
browser-free login. Check MCP tool availability and confirm the Slack workspace
after signing in.

To have Hub hold the app's login for every configured agent, run
`hub mcp auth setup SERVER_KEY`; see
[Hub-held MCP logins](mcp-sessions.md#use-a-project-definition). The app lists
Hub's callback among its redirect addresses for this. An app created by an
earlier Hub version gains it when you run app creation for it again.

## Create the app only

To create the Slack app without a Hub project, run:

```sh
hub mcp app create slack --app-only
```

You need an interactive terminal and the configuration token. You don't need a
Hub project, agent setup or Claude Code. The server key is `slack-<folder>`
from the current folder's name; pass `--server-key` for another. Review the app
and enter the token at the hidden prompt. Hub creates and verifies the app, then
prints its management URL, app ID and
client ID, and a Claude Code `.mcp.json` document such as:

```json
{
  "mcpServers": {
    "slack-acme": {
      "type": "http",
      "url": "https://mcp.slack.com/mcp",
      "oauth": {
        "clientId": "1234567890.1234567890",
        "callbackUrl": "http://localhost:3118/callback",
        "callbackPort": 3118
      }
    }
  }
}
```

Add the entry to your agent's configuration yourself, then authorize it with
`claude mcp login <server-key>`. Claude Code may then share that login with
other projects using the same entry. To keep the login to one project, run
`hub mcp auth setup <server-key>` in the project before logging in; see
[Servers with their own OAuth app](mcp-sessions.md#servers-with-their-own-oauth-app). `--project`, `--agent` and `--claude-bin`
are refused with `--app-only`.

Hub keeps no checkpoint in this mode. If a create request's result is
uncertain, find the app in Slack settings and rerun with
`--app-only --app-id APP_ID --client-id CLIENT_ID`; Hub verifies and repairs
that app instead of creating another one and prints its configuration. To add
the app to a Hub project later, run `hub mcp app create slack --app-id APP_ID
--client-id CLIENT_ID` in that project.

## Resume and recovery

Rerun in the same project with the same server key. Use
`--server-key slack-acme` to select it directly. The review names the saved app
and keeps its app ID, client ID and callback. Use `--name` to update its display
name. If Hub reports an unfinished publication, run `hub setup` for the same
project to recover it, then rerun app creation with the same server key.
Cancellation after creation retains the remote app and its checkpoint.

An interrupted create request may have succeeded remotely. Hub records that
uncertainty before sending the request and blocks automatic recreation. Find
the app in Slack settings and resume with `--app-id APP_ID --client-id CLIENT_ID`.
These IDs are public identifiers; do not supply a client secret. This route
also recovers an existing app whose local checkpoint is unavailable. An existing
server source without a checkpoint requires this recovery or a different key.

Free a busy registered callback port before retrying. Hub retains the port
instead of choosing an unregistered replacement. Slack rate limits report the
retry delay; retry after that delay. Existing apps whose MCP setting is disabled
are repaired through manifest validation, update and export verification.

## Current limits

The guided native path supports Claude Code. Codex is rejected before remote
creation because its callback derivation and credential isolation still need
acceptance. The shared publisher has fixture-tested Claude and Codex encodings;
that does not establish a working Codex app-creation flow.

The command verifies the saved Slack app settings and publishes the selected
configuration. Sign in through Claude Code and check tool discovery, the
authorized Slack workspace, and the signed-in identity in the client you use.
Test token refresh and credential isolation separately if your workflow
depends on them.
