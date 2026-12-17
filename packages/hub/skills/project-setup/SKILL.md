---
name: project-setup
description: Analyze and configure a project for reliable Hub workspaces, including ignored dependencies, setup commands, isolated services, Docker Compose and browser gateways. Use for project onboarding or workspace setup gaps.
---

# Set up a project for Hub

Turn the project's actual development workflow into reproducible Hub workspace
configuration. For a specific setup gap, inspect and fix the affected settings
and prerequisites. Use the full inventory for project onboarding. An assessment
produces findings. A setup request includes the scoped configuration edits.

## Complete a setup request

For “set up Hub”, call `setup`. It creates missing project configuration,
registers this directory and publishes the agent integrations together.
Hub's own integration is automatic. Preserve saved agents; pass `agents`
only when the user requests a different selection. The host shows a short
summary for meaningful changes. Routine owned updates need no new decision.
Use `setup_preview` only for requested inspection. Set `details: true` for the
full inventory. If the host cannot show a required confirmation, give the
user the returned terminal command or use a session that can confirm.

When Hub's MCP tools are unavailable, run `hub setup --yes --json` through
the host's command interface. Select the agent explicitly when the intended
host is known or detection is unavailable, for example with
`hub setup --yes --json --agent codex`. Do not copy review digests or drive
terminal pickers with synthetic keystrokes. For ownership conflicts, inspect
their exact locations and preserve independent edits.

For “set up Hub and Shield”, run Hub setup, then use Shield's connected setup
tools for its policy and integration. In an initialized Shield project, inspect
its status and repair its Hub integration only when needed. Preserve existing
packs and settings. Call Hub `setup` after Shield writes or changes its
definition. Shield owns its policy decisions and confirmation.

Use setup's result directly. A quiet `state: unchanged` needs no follow-up
probe. Follow a scoped repair in the affected checkout. Enable disabled
enforcement only when requested, using Shield's reviewed tool. Report
required reloads only for affected agents.
Files alone do not prove that the host loaded new hooks.

Setup does not start application services, install project dependencies or
change unrelated permissions. For broader workspace configuration, continue
with the inventory below.

## Build a private inventory

Inspect project instructions, manifests and lockfiles, development scripts,
ignore rules, environment examples, Compose files and existing Hub configuration.
Use `workspace_list`, `workspace_show`, `config_plan` and `doctor` where relevant
to distinguish saved configuration from current host prerequisites. Do not start
services merely to discover what exists.

Keep the detailed inventory in working context. Do not create a tracked report,
task note or agent instruction dump. If durable private findings are requested,
use a user-selected ignored local destination, with no secret values. Report only
the decisions, changes, blockers and verification the user needs.

For each runnable part of the project, identify:

- Its working directory, executable/toolchain, install/build/code-generation
  prerequisites and the authoritative lockfile or version declaration.
- Ignored inputs missing from a fresh worktree: dependency trees, generated
  clients, local configuration, credentials and required fixtures. Record paths
  and purpose without dumping private contents. Distinguish reproducible inputs
  from mutable application data and caches.
- Long-running services versus finite commands, startup ordering, readiness,
  ports, browser origins, external dependencies and persistent state.
- Host requirements such as Docker and Compose, the selected local engine,
  database tooling or external login. Mark unknowns rather than inventing values.

Use `config_schema` for exact YAML fields. Use `docs_read` for details on the
feature you're configuring.

## Make new checkouts usable

Choose the checkout provider from project evidence: ordinary Git by default,
Gate for an initialized combined worktree, or directory attachment when managed
creation is inappropriate. Keep Gate repository operations with Gate. Hub owns
creation and removal of Hub workspaces. Check provider support when workspace
preparation depends on it.

For a blocked checkout, read `workspace_show` and resolve its prerequisite.
Use `workspace_prepare` for the current attempt, or its pinned
`next_actions` call. Supply a revised source only when the user chooses one.

Maintain shared hub.yml (or its existing .config location) for portable settings
and the ignored hub.local.yml beside it for machine-specific choices. Use `init`
only when configuration is absent; preserve existing configuration rather than
reinitializing it. Verify that private overrides and .hub/local/ state are ignored.
Do not confuse project runtime configuration with .hub/config.yml, which governs
agent configuration published by `setup`.

Use checkout.copy for selected reusable ignored paths such as node_modules,
apps/*/node_modules or vendor. It is a map of checkout-relative patterns to
booleans, not a list; a star matches within one path segment. Local entries merge
by key and false disables a shared entry. Check source and destination eligibility:
ordinary Git paths must be ignored; Gate also permits unowned paths under its
provider rules. Avoid broad home/cache copies and do not change ignore rules just
to hide source work or make it disposable.

Copies are independent snapshots, with fast copy-on-write where supported and
a full-copy fallback. Inspect symlinks and absolute paths in dependency trees or
virtual environments before choosing reuse. Copies can mismatch the selected
revision's lockfile. Keep a reproducible install/repair command, and do not copy
live databases or mutable service state as dependencies. Creation can succeed
with skipped or failed copies; inspect copy outcomes before declaring readiness.
Copies happen only at creation and never overwrite existing destinations.

Secrets and developer-specific files such as .env belong in private copy entries
only when needed and authorized. Hub neither copies them automatically nor loads
root .env implicitly for Compose. Local overrides needed in new checkouts must
also be explicitly copied or recreated. Keep secret values out of shared YAML,
logs and reports. Copied ignored files are disposable with the checkout; use
owned persistent data for state that must survive it.

## Model the runnable workflow

Put long-running processes under services and finite install, build, migration,
seed and test work under commands. Use literal executable/argument arrays and
checkout-relative cwd values. Prefer existing project scripts. Express dependency
edges explicitly: completed for finite prerequisites, ready for checked services.
Registration and creation do not execute setup commands or start applications.

Replace conflicting fixed development ports with named Hub ports. Make processes
consume their allocated values, bind exactly to IPv4 loopback and fail rather
than silently select another port. Use meaningful readiness checks. A consumer
receives another service's ports only through ready dependency edges. Set
workspace-specific paths and explicit environment inheritance where needed;
do not silently share mutable data, sockets or output directories across workspaces.
Check write-guard writable roots against the chosen tools when that guard is used.

For Docker, keep infrastructure in Hub Compose groups so Hub owns generations,
ports and cleanup. Inspect existing Compose rather than wrapping arbitrary Docker
commands as process services. Select an explicit available local docker_context;
do not assume Docker Desktop or change the user's global context. Declare every
published TCP endpoint in Hub and bind it to 127.0.0.1 with its allocated port.
Use workspace-scoped named volumes/networks and supported checkout/owned-root
binds. Flag incompatible fixed container names, external/custom resource names,
privileged settings and Docker socket mounts rather than weakening isolation.

Compose models and build/bind inputs are frozen before execution admission:
required inputs must already exist; a dependency command cannot generate a
missing mount or build input during that same admission. Separate such preparation
from startup. Preserve retained volumes and make migrations/seeds explicit;
never reset existing data to make onboarding pass. Read the Compose guide for
supported secret/config snapshots and health-check requirements.

For browser services, decide whether direct URLs suffice or stable workspace
origins need the optional manager gateway. A route names the service's own port
and requires explicit readiness. Check allowed hosts, redirects, CORS, cookies,
OAuth callbacks and HMR against workspace-specific localhost origins. Preserve
host-only cookie isolation and avoid hardcoded source-workspace URLs. The gateway
provides loopback HTTP, not certificates or public ingress; raw TCP uses direct
endpoints. Inspect `process_gateway_status`; use `process_gateway_enable` only
within requested runtime setup, then obtain actual addresses from `process_url`.
Do not replace an existing proxy or listener.

## Verify and hand over

Use `config_check` and `config_plan` to validate the effective shared/local
configuration and dependency closure. Explain host prerequisites still missing,
including unsupported platform/provider features. Configuration validity alone
does not establish install success, Docker admission or application readiness.

Managed creation starts from committed revisions, not source working-tree edits.
Account for uncommitted setup changes before testing a fresh workspace; do not
commit or copy dirty source implicitly. Use an authorized fixture or test the
existing checkout when that is the available scope.

When workspace/runtime verification is within the user's scope, use
`workspace_create`, inspect `operation_show` and `workspace_show` until preparation
has a known outcome, then run the selected setup or service targets with
`process_run`. Check copy results, readiness and `process_url`. A returned operation
or detached execution is not a successful start. Use the narrowest meaningful
project check; exercise two workspaces only when concurrent isolation validation
is requested. Name owned test resources and clean up only those resources through
Hub, preserving retained data and existing sessions.

If agent publication is requested, review `setup` separately from runtime setup;
it publishes agent configuration and does not install project dependencies.
Finish with concise changes, exact install/start entry points, checks actually
performed and remaining blockers or unverified behavior. Do not claim a ready
workspace from YAML validation alone.
