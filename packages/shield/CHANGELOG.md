# Shield changelog

## 0.98.0

### Agent review of scripts

- Have a local coding agent CLI (`claude`, `codex` or `gemini`) review a script before Shield lets it run. Choose the reviewer with `shield reviewer set`, then set `agent_review: true` on a rule. The reviewer can allow, ask or deny; Shield's own protections and Deny rules run first, and a missing, slow or invalid review asks you. See [Agent pre-evaluation for scripts](docs/agent-review.md).

### Policy rules

- Trust literal inline programs such as `python3 -c CODE` or `node -e CODE` with `trust_inline_code: true` on a bounded Allow rule. Inline code keeps asking without it, and so does code Shield can't read directly. See [Trust directly supplied inline code](docs/policy-rules.md#trust-directly-supplied-inline-code).
- Apply `trust_execution` to script files run with `sh`, `bash` and `zsh`. Shell trust is blocked when Shield observes a startup variable such as `BASH_ENV`. See [Trust a bounded command that executes code](docs/policy-rules.md#trust-a-bounded-command-that-executes-code).
- Allow a local `git fast-export | git fast-import` pipeline with the `git_fast_import_pipeline` requirement, which checks the producer and the destination repository together. Other input to `git fast-import` still asks. See the [rule reference](docs/rule-reference.md#verified-local-git-fast-export--git-fast-import-pipelines).
- Match temporary folders that Shield verifies belong to the requesting session with the `session_temp` path root, or accept them for a command option with `accept: verified_session_temp`. Antigravity's conversation `scratch/` folder supplies this root. See [Check paths in command arguments](docs/policy-rules.md#check-paths-in-command-arguments).

### Agent hooks

- Decide `sh -n FILE`, `bash -n FILE` and `zsh -n FILE` syntax checks through file-read policy, as Shield does for `node --check`.
- Let agents work in Git worktrees of the project that you attached to Hub, as they can in workspaces Hub created. This needs a Hub version later than 0.97.0.

### Setup

- Skip background launcher maintenance while another Shield process is publishing, instead of printing `review-locked`. Explicit setup waits for the other process and can be cancelled.

## 0.97.0

### CLI and setup

- Update Shield in place with `shield update` (`shield update --check` to inspect first), which checks for the latest stable release, verifies the download with the installer's pinned key, preserves installation receipts and supports plain and JSON output. See [Update Shield](docs/installation.md#update-shield).
- Show a non-blocking advisory in `shield status` and `shield doctor` when Antigravity hooks are installed and personal settings still allow `auto` mode or omit the terminal sandbox. Offer the Antigravity CLI startup choice across interactive `shield setup`, `shield init` and `shield mcp setup` (including `--repair` and `--pending review`) while preserving `toolPermission: "proceed-in-sandbox"`. See [Start Antigravity with plain agy](docs/google-agents.md#start-antigravity-with-plain-agy).
- Start approval prompts and refusals with `Shield:` without the version number across all agents, matching the refusal code and troubleshooting guides.

### Agent hooks

- Model GNU `ls` long and short options (such as `--time-style=long-iso`, `--sort=size` and `--zero`), treat a separate word after `--color` as a path, and apply recursion and hidden-entry checks to `--recursive`, `--all`, `--almost-all` and `-f` while leaving symlink-following recursive walks unverified.
- Preserve working-folder, wildcard, missing-target and `argument_paths` file evidence across read-only and check-only commands (`date` and `hostname` without setting values, `uptime`, `sleep`, `whoami`, `id`, `uname`, `[` / `test`, metadata-only `ps`, `rustfmt --check`, read-only `git grep` and read-only `gate` forms) and across disjoint literal output redirections for non-interpreter commands, and name the earlier command or pipeline stage when evidence is lost.
- Keep one-time hook retries within reviewed permissions: require an exact match for blocked Codex callbacks, explain late sandbox escalations, leave unreviewed sandbox prompts to Codex when both callbacks omit the option, and route hook approvals to the right project.
- Prevent parallel hooks in a new explicit-access session from failing revalidation with `policy-changed`, preserve evaluated shell analysis when handoff revalidation fails, and wait on the history lock concurrently while supervising checked runs so short history reads do not drop decisions or delay interrupts or timeouts.

### Policy rules

- Combine regular expression fragments and escaped setting references in a `regex` text selector with `setting-regex-parts-v1`, expanding list settings as alternatives at each occurrence and validating the assembled expression when the pack is loaded. See [Literal values in a regular expression](docs/policy-rules.md#literal-values-in-a-regular-expression).

## 0.96.0

### Setup

- Recover an interrupted setup that no longer matches your project: choose **Cancel and restart setup** to review what Shield can restore, then start again with the current policy and agents. Shield offers to review conflicting settings only when it can still apply them, and `mcp_setup` tells agents to request cancellation first when the saved setup is out of date.
- Start Antigravity with plain `agy` and let Shield answer its ordinary command prompts. Interactive setup can offer **Antigravity CLI startup for all projects**, which sets Agent Mode to `accept-edits` and turns on the terminal sandbox in your personal Antigravity settings. It applies to every project, including ones without Shield, and **Keep current settings** is the default. See [Start Antigravity with plain agy](docs/google-agents.md#start-antigravity-with-plain-agy).
- Setup reviews and prompts are shorter and easier to scan, with distinct colors for questions, selections and keyboard shortcuts.

### Agent hooks

- Let your rules decide `git apply path/to/file.patch` in projects with explicit access when the command runs on its own from the worktree root. Shield asks Git which files the patch changes and still applies protected paths and your read and write exclusions. Patches with renames or binary changes, and patches on standard input, still need review. See [Applying a saved Git patch](docs/project-review.md#applying-a-saved-git-patch).

### Security

- **Breaking:** custom registries that use versioned trust need a schema 2 root and signature documents signed with both Ed25519 and ML-DSA-65 keys. Before you run `shield registry trust`, check both key fingerprints with the publisher. Shield can't load a schema 1 root you already trusted, and `shield registry trust` can't replace it. If you use packs from such a registry, stay on 0.95.0 for now. The built-in registry and custom registries without versioned trust aren't affected.

## 0.95.0

### Policy rules and diagnostics

- Apply project MCP rules on `host:<name>` to any server configured in the agent's settings, with or without an installed permission pack; a project rule's `allow` answers the agent's prompt, undecided calls stay with the agent, and an `ask` or `deny` rule refuses the call when the agent's settings cannot identify the server.
- Expand `~/` values in listed MCP rule arguments to absolute paths when matching, accept `.` for the project folder in `deny_read` and `deny_write` under schema version 2, and report the missing or unknown field with its line and column (without quoting values) when a rules or configuration file fails schema validation.
- Start approval prompts and refusals with the Shield version, report version and build details in `shield status` and `shield doctor`, open patch refusals with their outcome, guide allowed `git pull` refusals toward separate fetch and merge commands instead of a policy rule, and point to history only when a decision was recorded (naming the failed check otherwise).

### Agent hooks and terminal UI

- Resolve literal shell brace lists such as `src/{goal,suite}` in both POSIX and Bash dialects unless an earlier command in the same source may have changed brace expansion, and decide local `curl` requests with a literal JSON body across any data option, safe literal headers, and fetch output/retry options (redacting sensitive header values from evidence and recognizing Basic `Authorization` headers).
- Unify terminal proposal and review styling with TUI Kit 0.8 semantic roles across Dark and Light themes and color-fallback modes while keeping machine-readable output separate.
- Document Antigravity command approval behavior on launch and resume, and document when a person can allow one denied request.

### Security and release verification

- **Breaking:** refuse the built-in main pack registry when its ML-DSA-65 signature pin is missing or empty, keeping custom registry trust settings independent of the built-in key. Builds from source must run from `packages/shield/` so Cargo loads the reviewed pin.
- Require ML-DSA-65 release signature verification in addition to platform signatures for candidate installs and published installers.

## 0.94.0

### Agents and Hub integration

- Apply Hub's reviewed MCP server and tool decisions when `permissions.authority` is `shield`, combining them with Shield's own rules (the stricter decision wins) in both live hooks and `policy_evaluate`, and answer native prompts in Claude Code, Codex, Antigravity and Copilot CLI. New projects include `.hub/local/agent-config/tool-decisions.json` in `access_paths.deny_write`.
- Apply installed pack MCP rules to Copilot CLI `<server>-<tool>` calls by reading Copilot's MCP config files (`mcp-config.json`, `.mcp.json` and `.github/mcp.json`), refusing ambiguous or unreadable configurations when pack MCP rules are installed, and falling back to the nearest remaining project folder when the working directory was deleted.
- Allow Antigravity sessions to create, edit and remove files in their current conversation's scratch folder and read Antigravity's generated MCP tool schemas, matching live hooks in `policy_evaluate` previews.
- Offer one-time approval for an Ask a Codex prefix covers while a session grant is active (while keeping policy denials refused), refresh `.codex/rules/shield.rules` automatically on the next request after policy edits that only remove or narrow prefixes, accept project-relative executables such as `./vendor/bin/phpunit` in pack prefixes (`codex-relative-executable-prefixes-v1`), and check agent-file drift in `shield doctor` (and note when files were not compared in `shield status`).

### Agent hooks

- Keep a pipeline stage's file evidence unless another stage may change files, so file-checking rules cover commands such as `node tools/check.mjs | head`, check environment requirements for literal commands in any position, and name the stage or output redirection that kept a requirement from being checked.
- Decide more shell constructs without prompting: resolve wildcards after an output redirection to a literal file they cannot match, check `**/` across both Bash and zsh file lists for read-only commands, decide plain literal variable assignments by the commands that use them, decide `grep -e "$name" FILE` by its options and paths when rules do not depend on the search text, model `sed` `{...}` blocks and `n`/`N` commands plus `find` reference-file tests (`-newer`, `-anewer`, `-cnewer`, `-Bnewer`, `-mnewer` and file-based `-newerXY`), analyze unquoted shell here-documents as they expand, and stop allowing `test "$(command)" = text` when a rule could match the output.
- Decide `cd <missing project folder> && command` as if the folder existed, check read-only commands after `cd <folder>;` from that folder, name the folder a failing `cd` resolved from, and offer host-valid approved-folder and unresolved-`cd` recovery commands per agent.
- Apply execution trust to file wildcards in `;` and `&&` lists, allow running other products' `mcp serve` with ordinary variables, allow managing `.shield` and `.config/shield` strictly inside verified temporary write roots outside enrolled projects, and allow running a project's own local Shield build against verified temporary `HOME` and project folders under ordinary policy or pinned session grants.

### MCP server and policy diagnostics

- Report the conversation reference beside `session_mode_set`, `session_grant_list` and `session_grant_propose` calls so `session_mode_set` can be a session's first request, distinguish unknown or expired session references, report a first temporary-policy proposal as pending, name both versions when a newer Shield requires reconnecting, and explain when the working directory is in a separate nested Shield project in both hooks and `policy_evaluate`.
- Name the `deny_read` or `deny_write` list, path, unmet requirement, matching rule, unresolvable shell word, or `env`/assignment-prefix variables in refusals and native approval prompts, identify long commands by their opening words, and strip control and text-direction characters from human-facing reasons.
- Expose nullable UTC `observed_at` timestamps on `pack_updates.sources` entries with clearer cached-metadata wording, and clarify exact `rule_ref` lookup versus paged listing in `rule_list`.
- Support `requirements.executable_blake3` (`executable-blake3-v1`) to pin a canonical project executable by BLAKE3 digest in temporary `rule_add` grants, refuse proposed rules that set Node trust settings explicit policy ignores, and report existing custom rules that do in `shield doctor`.

### Security and platform

- **Breaking:** HTTPS pack registry downloads require TLS 1.3 with hybrid post-quantum key exchange (`X25519MLKEM768`) by default.
- On Windows consoles, interactive prompts combine pasted key bursts into a single paste event so pasted line breaks do not confirm prompts, deliver non-ASCII Alt-code symbols as character input, and leave Ctrl-Z and Ctrl-Alt-Z as ordinary input.

## 0.93.0

- Verify both ML-DSA-65 and Ed25519 signatures on the built-in pack catalog. Shield refuses an update if either signature is missing or invalid.
- Use Shield with OpenCode 2. OpenCode handles its own permission prompts.
- Refuse commands that run code as it downloads.

## 0.92.0

### MCP server

- **Breaking:** `policy_evaluate` returns the decision, the rules behind it, unmet requirements and the next step. Pass `details: true`, or `--details` in the CLI, for the full evaluation with `explanation`, `analysis_coverage` and `normalized_request`. Read a matched MCP server's identity from `mcp_match.server`. See [diagnostic input](docs/project-mcp.md#diagnostic-input-and-snapshots).
- `policy_evaluate` applies the same fixed path protections as the live hook to shell and file requests, and reports in `protection` when one overrides your rules.
- Proposal command checks count an allowed shell sample with one command, so web fetch rules for `curl` and `wget` can be proposed.
- `status` and `doctor` say when a newer Shield is installed that the session can load only by reconnecting.
- A registry that can't be reached, times out or sends an unusable response is reported with the cause, such as its HTTP status, instead of as a mistake in the arguments. See [troubleshooting](docs/troubleshooting.md#shield-could-not-read-a-registry).
- `pack_update` reports no change when the selected releases are already installed, instead of preparing an empty review.

### Agent hooks

- More read-only commands are decided without a prompt: `jq` with options after its files or a program file named by `-f`, `diff` against `/dev/null`, `test` and `[` comparisons of quoted command output, and commands that follow a `tar` listing or `tr`.
- Loops over project wildcards, such as `for f in src/*.ts`, are checked for each file they name.
- `~/` and `$HOME` resolve in hooks on macOS and Linux, and a wildcard character in a value set before a command, such as `URL=http://localhost?a=b npm test`, is literal.
- Your rules decide routine Git commands whose result can't be known in advance, such as `git pull` and `git rebase -i`, in projects with explicit access policy. A command that would change a protected file asks instead of being refused. `git rebase --onto` is checked before it runs.
- Checking a `git stash apply` starts fewer Git processes, so it no longer asks on a busy machine because it ran out of time.
- Requests that start with `env`, `timeout`, `gtimeout`, `nohup` or `nice` get the decision of the command they launch in previews, checked runs and MCP calls, as they do in the shell.
- A session whose working folder was deleted can continue with web and MCP calls, file tools that use absolute paths, and commands that start with `cd` to an existing absolute folder.
- `cd` resolves in more cases: to a parent folder, and after a redirect writes a file.
- Searching a folder after a command that changes files is decided as it is on its own.
- An `exit` without a status or with a number needs no approval of its own.
- Refusals name the cause: the shell syntax error, the option a rule doesn't declare, the path that couldn't be checked, or the variable that stayed unknown.
- While enforcement is disabled, folders outside the project that `access_paths` approves are admitted, and a new approval applies to the next request.
- Claude Code sessions started in a subfolder of the project can read their own output folder, also with absolute wildcards.

### Antigravity CLI

- Antigravity runs calls your policy allows without its own prompt, including shell commands that write files in approved folders. It still asks for calls no rule or approved folder covers, and for programs another command launches unless a rule trusts them. See [Gemini CLI and Antigravity CLI](docs/google-agents.md).

### Policy rules

- The `ignore_case` selector compares names such as a GitHub `OWNER/REPO` without letter case. It requires `ignore-case-selectors-v1`. See [values that ignore letter case](docs/policy-rules.md#values-that-ignore-letter-case).
- `relative_to` on an `argument_paths` option resolves its relative paths from the folder another option names, such as `--cwd`. It requires `argument-path-folder-v1`.
- A `trust_execution` rule can cover scripts and working directories in any approved write folder, including the agent's temporary folders.

### Setup and permission packs

- New projects list Shield's policy files and the agents' settings files in `access_paths.deny_write`, so agents can read them but not change them. Existing projects keep their lists. See [protected files](docs/project-review.md#protected-files).
- Hub workspaces get the Codex rules their project already publishes, even when the workspace's policy differs elsewhere. Setup asks only about prefixes that are new.
- HTTPS registries are read with hybrid post-quantum key exchange when the host supports it.

## 0.91.0

### MCP server

- **Breaking:** `history_list` returns compact rows with the entry ID, time, agent, session, command, decision, approval state, outcome and deciding rule. Each row's `details` names the `history_show` call that returns the full evaluation, request and observations. See [project review](docs/project-review.md).
- **Breaking:** `policy_compare` lists each side's decision, reason, applied rules and unmet requirement checks instead of the full evaluations. Pass `details: true`, or `--details` in the CLI, for those.
- Tools that show or act on packs, rules, requests, registries and history entries accept several items in one call, and so do the matching CLI commands, such as `shield pack add` and `shield request approve`. Changes still need your confirmation.
- `rule_list` and `shield rule list` accept `scope` to list only custom or pack rules, and `query` to find rules by ID, executable or reason.
- `history_list` and `shield history list` filter by agent session with `session_id` or `--session-id`.
- `suggestion_list` scans the whole retained history, so newer records from other sessions no longer hide the selected session's requests.
- `policy_evaluate` and proposal command checks accept commands in the agent's temporary folder and reads of Claude Code session output, as the live hook does. The result warns when the folder belongs to another project or an environment requirement couldn't be checked.
- Repeating a `policy_propose` call that a policy change made stale prepares a fresh review, unless the call set an `idempotency_key`. Command checks without enough samples are refused before preparation starts, and a proposal whose Allow rules are all exact needs only one allowed sample, unless it adds, updates or configures a pack.
- A cancelled approval form is reported as cancelled instead of declined, so an agent can offer the change again if you still want it.
- Errors in rules and other arguments that accept several shapes name the actual mistake instead of an unrelated unsupported field.

### Agent hooks

- More read-only commands are decided without a prompt or rewrite: chains and pipelines whose commands only read, unquoted `grep` filters such as `--include=*.rs` in a pipeline, wildcards in folder names and temporary folders, and `rg -g !node_modules`.
- A known variable joined to other text, such as `logs/$name`, resolves without quotes when its value has no spaces or wildcards. A variable followed by a colon and a letter, as in `$image:latest`, needs braces, `"${image}:latest"`, because zsh would change the value.
- On Windows, commands after `cd` in Bash are decided in the folder they run in.
- Codex receives the conversation reference it needs for session modes and session grants.
- When a refused request belongs to another project, such as a sibling checkout, the message names that project and the terminal command that approves it.
- MCP refusals name the server alias and say whether its entry is missing, different from the reviewed connection, unreadable or also defined in another scope. See [refusal codes](docs/hook-refusal-codes.md).

### Permission packs

- Packs from local folder registries update when their lock entry omits the location. `status` lists every available update, and an update that changes nothing says why, naming the requirement that holds a release back.
- A pack's own Ask rule decides the form it names, even when the pack also has an Allow fallback with requirements.
- A pack that can't be saved is reported as a cache folder problem, with [steps to fix it](docs/troubleshooting.md#shield-could-not-save-a-pack-in-your-user-cache-folder).

### Setup and diagnostics

- Repairing setup through `mcp_setup` also repairs Shield's own files for Hub, and names Hub setup only once those files are current.
- `status` and `doctor` tell apart missing, outdated, edited, conflicting, unreadable and shadowed MCP connections, and name the entry to fix when it would block setup. See [troubleshooting](docs/troubleshooting.md).
- Policy errors in setup and doctor name the file, rule and capability to correct. A configuration without a `packs` key counts as having no packs.

## 0.90.0

### MCP server

- A new `approvals` setting in `config.yml` or `config.local.yml` chooses which of Shield's own MCP tools ask you before they run. Set a tool such as `pack_list` to `ask`, and the agent shows its arguments in a form before the call runs. Tools that change policy or settings always ask, and a setting that allows one of them, or names a tool Shield doesn't publish, stops the MCP server with an error. Reconnect the server after changing it. See [settings](docs/policy-files.md#settings).

### Agent hooks

- Read-only and reviewable commands near protected paths follow ordinary policy instead of being treated as changes. This covers `cd`, `pushd`, `realpath`, `readlink`, `df`, `du`, `dirname` and `basename`, `git hash-object` without `-w`, `git archive` scoped to the paths it names, and `cherry-pick` or `revert` with `--continue`, `--skip` or `--abort`. Branch switches in other checkouts no longer refuse when the project's policy covers private state.
- Restoring a policy file with `--git-dir` and `--work-tree` in the project or one of its Hub checkouts opens the one-time review instead of a refusal.
- `mcp serve` is refused only when the program may be Shield itself. Gate, Hub, Testrun and Workbench servers launched plainly follow ordinary policy.
- When an MCP call comes from outside the project and the host doesn't report its session folder, the refusal tells the agent to change back to the project folder instead of running doctor.

### Antigravity CLI

- Shield decides MCP calls to servers configured in Antigravity's own `mcp_config.json` files, so calls your permission packs allow run without Antigravity's own prompt. Servers with headers or OAuth, and sessions with more than one workspace folder, keep Antigravity's prompt. Status and doctor list the servers Shield found. See [Gemini CLI and Antigravity CLI](docs/google-agents.md).
- Commands that request `BypassSandbox`, such as `gh`, follow policy like other commands instead of falling back to Antigravity's prompt.
- An empty MCP settings file, which Antigravity creates for new users, no longer makes setup refuse.

## 0.89.0

### Permission packs

- `shield pack add` first asks whether to use the pack's defaults or customize its settings. Defaults keep optional settings inherited and still ask for required ones; `--defaults` takes that route without asking. When you customize, Shield can offer compatible answers from a pack you already installed, and the settings review shows where each value comes from (`your choice`, `from pack`, `already set` or `pack default`) before the permission review. See [add a pack](docs/operator-experience.md#add-a-pack).

### Agent hooks

- Claude Code MCP calls keep working after the agent changes into another folder, such as a sibling worktree. Shield binds them to the folder the session started in instead of refusing them with `mcp-binding-changed`. MCP calls from the project's Hub workspaces, or from a folder granted by `access_paths`, are also accepted, like file and web tools. When the host doesn't report the session folder, the refusal tells the agent to change back to the project folder instead of sending it to doctor, which has nothing to repair.

## 0.88.0

### Permission packs

- **Breaking:** Shield no longer contacts Docker, or any other program or service, to decide a request. The `shield docker inspect` command, the `supabase_test_db` requirement and the `supabase-test-db-v1` and `docker-context-exec-trust-v1` capabilities are removed, and Shield refuses packs and rules that use them. Reads inside containers through `ls`, `cat`, `head`, `tail`, `wc`, `find` and `grep` follow the ordinary rules for those programs. Re-add the Docker pack from 0.3.1 and the Supabase pack from 0.2.1, which need this version.
- Any pack or custom rule can trust the program a command launches, such as the program `docker exec` runs: set `trust_execution: true` on an Allow rule whose argument grammar ends where that program starts. Explicit Ask and Deny rules for the program still apply. See [trust programs a command launches](docs/policy-rules.md#trust-programs-a-command-launches).

### Agent settings

- **Breaking:** agent settings in the project and its Hub checkouts, such as `.mcp.json`, `.claude/settings.json` and `.codex/hooks.json`, follow your policy and `access_paths` like other files. Shield no longer blocks changes to them or asks before reading them, so an agent your policy allows to change them can also remove Shield's hooks. To keep agents out of one, list it in `access_paths.deny_read`, or in `deny_write` with configuration `schema_version: 2`; with schema version 1, use a Deny rule whose path filter names the file.
- **Breaking:** `shield protection set` and the MCP `protection_set` tool are removed. Shield ignores a `protection` key in `config.yml` or `config.local.yml`, and `status` reports it until you remove it. Hub definitions that still list `protection_set` keep working.
- Changes to the agent's own configuration folder, such as `~/.claude` or `CODEX_HOME`, stay blocked when it lies outside the approved folders, with one-time approval. Direct edits of the `.shield` policy files, runtime state and caches stay blocked.
- `gate rm --cached` and `gate apply --cached` count as index access, like `git rm --cached` and `git apply --cached`, so unstaging agent settings follows policy.

### Commands and setup

- Execution trust works in plain pipelines and command lists. Every stage still follows policy, and commands whose rules need file checks ask when another stage could change those files. When trust cannot apply, the message explains why.
- Wildcard checks account for later loop iterations that may create matching files.
- Chained BSD `sed -i ''` edits follow file policy without an unnecessary approval request.
- Repeated setup stays unchanged when agent settings contain the same JSON keys in a different order.
- Agents cannot run Shield's operator commands through PTY programs such as `script`, `unbuffer` or `winpty` to answer terminal confirmations themselves.
- `shield mcp serve --project PATH` serves the named project even when the session belongs to another project. The setup-generated `--project .` still discovers the session's project.

## 0.87.0

### Permission packs

- **Before upgrading:** this version needs packs in pack format 2, and the Canonic registry has none yet. They will be published after this release. Until you re-add your packs, agent requests in projects that use them ask for approval.
- **Breaking:** packs no longer have Loose, Recommended and Strict profiles. Every pack rule has one decision, `allow`, `ask` or `deny`, and each pack behaves as its Recommended profile did. To change one rule's decision for a project, use a rule override with `shield pack configure --override`.
- **Breaking:** pack `variables` are now `settings`. Packs declare a `settings` section and select values with `{setting: NAME}`, in selectors and in `when` tests. The capabilities are renamed to match: `settings-v1`, `setting-parts-v1`, `setting-prefixes-v1`, `setting-exact-parts-v1` and `setting-list-branches-v1`.
- **Breaking:** packs use pack format 2 (`schema_version: 2`). Shield refuses packs in format 1, pack selections that name a `profile` or `variables`, and saved review state that records profiles, and pack commands report that the project's packs need re-adding. To recover, delete the `packs` and `disabled` entries from `config.yml` and `config.local.yml` in your project's Shield folder, then re-add each pack with `shield pack add` from registry releases in pack format 2, supplying its settings again. Custom rules are unchanged.
- Pack dependencies no longer map profiles; each dependency applies its own rules.
- A pack setting can declare a `group`, a short heading that gathers related settings. Setup questions show it before the setting's name, and `pack_info` lists it with each setting.

### Setup and MCP

- `shield setup --baseline` and `shield init --baseline` add the Baseline pack to a new project, replacing `--profile`. The MCP `setup` and `init` tools take `baseline: true`.
- `shield pack add` has no `--profile` option. The MCP `pack_add` and `pack_configure` tools take `settings`, the names of settings to ask about, in place of `variables`, and `pack_add` takes no `profile`.
- `pack_info` summaries report `outcomes` in place of per-profile outcomes, and permission groups report one `decision` and `on_unmet_decision`.
- `shield __internal test-pack` fixture files use `schema_version: 2`, with no `profile` in cases and `settings` in place of `variables`.
- `shield setup` can finish Hub publication in the same terminal, lets you pick agents when several are detected, and needs no confirmation when nothing changed.
- Setup repairs Claude Code and Codex launchers copied from another project after a review, and names the server and file when another entry conflicts.
- Moving direct agent installations to Hub keeps their hooks for optional agents such as OpenCode.
- Unattended setup leaves Codex's optional command prefix rules for you to review in a terminal. A new Hub workspace reuses the main project's rules when they match exactly.
- A policy change no longer fails with "maintenance captured an omitted integration file" when only some agents' folder access needs updating.

### Reads and commands

- Everything inside an approved read folder can be read unless `deny_read` excludes it, including Shield's own state in another checkout. Writes to Shield's state, cache and policy files stay protected in every folder.
- Agents can run read-only `shield` commands, such as `status`, `doctor`, `rule list` and any `--dry-run`, under ordinary policy. Commands that change settings still need you.
- Unquoted wildcards resolve the way Bash does for every command, inside approved read folders.
- `git replay` follows policy in repositories that hold agent settings. Supplying a merge driver on the command line counts as running code.
- Git rebase, merge and reset with explicit `--git-dir` and `--work-tree` options work when the policy files stay unchanged.

## 0.86.0

### Agent folder access

- Shield tells connected agents which folders they may write in, so they don't ask before writing where your policy already allows it. It publishes your effective `access_paths.write` grants to Codex (`sandbox_workspace_write.writable_roots` in `.codex/config.toml`), Claude Code (`permissions.additionalDirectories` in `.claude/settings.local.json`), Gemini CLI (`context.includeDirectories`) and OpenCode's older permission map. Shield's hooks still enforce exclusions and rules inside every listed folder.
- In a Hub project, agents can also reach the project's other checkouts that Hub created. These folders go only into agent settings files that Git ignores.
- Shield adds its entries beside yours and removes only the ones it added, when a grant is revoked, a workspace is removed, Shield is disabled or an agent is disconnected.

### Decisions and feedback

- A policy Deny that can be allowed once now says "Shield: denied" and names its deciding rule, instead of "refused" or "A rule requirement is unmet."
- When Shield can't verify a requirement, its message names the requirement and the operation and says that no one-call approval covers missing evidence.
- Claude MCP calls made from a nested project folder, such as a Gate worktree inside the session project, follow the session's policy instead of being refused as shadowed or `invalid-context`.
- `git diff <rev> --output=FILE -- <paths>` writes to an approved destination without asking.
- `find -L`, `find -H` and `find ... -follow` are checked against read rules like a plain listing.
- `git show` with commit IDs is checked like `git show` of a named revision, so `--stat` or a pathspec narrows it.
- Claude Code `WebFetch` calls with an `offset` are checked against URL policy instead of being refused.

### Approvals

- `request_list` lists recent requests first and accepts `session_id` and `approvable_only` filters. `history_show` shows the approval route for a linked hook refusal.
- Session grant alternatives can pin a verified local build with `executable_blake3`.

### Platforms

- macOS downloads require macOS 15 or later on Intel and Apple Silicon.

## 0.85.0

### Codex

- Commands that a Codex prefix rule covers but policy doesn't fully allow, such as a script whose rule lacks `trust_execution`, now explain what is missing and can be approved once. They were refused with `codex-prefix-unverified` and no way to continue.
- A prefix for one script, such as `node release.mjs`, no longer blocks other scripts run with the same program.

### Reviews

- Review any large change by proposal ID on hosts that confirm with Shield's form, such as Claude Code. Editing a rule that lists many scripts no longer fails because its approval arguments are too long. The form links to the full list of changes.
- A change too large for the form or its full report is refused with `proposal_review_too_large` before it is saved or replaces an earlier review.
- Setup and proposal reviews group Codex prefixes by pack, so large packs fit the approval limits with every name shown. Invisible characters in review text are escaped.

### Permission packs

- Packs can declare up to 256 `codex_executable_prefixes`, including names such as `[` and `:`. Packs with more than 16 prefixes or an extended name need `codex-executable-prefixes-v2` in addition to v1. Existing packs keep working.
- Support trusted container commands in version 0.2.2 of the `canonic/docker` pack.

## 0.84.0

### Permission rules

- Use `operand_indices` in `argument_paths` to check selected positional arguments as paths. For example, a rule can check the script in `node check.mjs status` without treating `status` as a file. Each selected argument must be present. Packs using this option need `argument-path-indices-v1`.
- Rule approvals show which argument positions Shield will check.
- Trusted scripts now follow their rules after a directory change such as `cd tools && node check.mjs`.
- Commands can run from an explicitly approved nested working directory while keeping the policy of the project that launched the agent.
- Reads and writes to `.codex/config.toml` now follow ordinary project rules. Explicit denials and read exclusions still apply.

### Sessions and updates

- When Shield is disabled or a session uses `allow-all`, ordinary scripts and shell commands that Shield can parse pass through to the agent's permissions. Shield still protects its own files and operator commands and refuses unreadable shell syntax.
- MCP replies no longer wait for new input or a deadline after blocked output or callbacks resume.
- Prerelease builds can load permission packs compatible with the upcoming release.
- Windows x64 and ARM64 downloads now include digitally signed executables.

## 0.83.0

### Permissions

- Read project files without extra approval by default, including Shield policy, runtime state, caches, and agent settings inside the project. Policy denials and read exclusions still apply, and existing protections for writes and removals are unchanged. To restrict these reads, add a read exclusion.
- Treat an absolute path that reaches the project through a symlink as inside the project. Links that leave the project stay protected.
- Decide `git --git-dir` commands that name a linked worktree's Git file like the plain Git command, including Gate repositories in a Hub workspace. Rules can check these paths with `accept: verified_main_checkout`.
- On Windows, ask about `git switch`, `git reset`, and `git stash` only when they change policy files. Recognize alternate spellings of protected names on macOS and Windows.

### Agent permission settings

- Let packs declare Allow, Ask, and Deny for exact MCP tools once for every supported agent. Shield publishes the decisions to Claude Code settings and to Codex tool settings in `.codex/config.toml`, and still checks each call its hook receives. An integration can name up to 2048 tools. Existing Claude-only declarations keep working.
- Let selected packs publish executable-wide Codex prefixes in explicit-policy projects. Custom rules that allow every argument can also publish the executable alone. Prefixes can use `~/` for tools installed under each person's home folder. Shield still checks the full command, including leading options such as `git -C`.
- Publish the active policy's native MCP permissions on first use in a new worktree, clone, or Hub workspace. Shield leaves entries you removed and servers you changed for `shield mcp setup` to review.

### Agents and setup

- Register Shield's MCP server in the project settings of Cursor, VS Code Copilot, Kilo, Kiro, Kimi, Qwen, Amp, Droid, and Augment CLI with `shield mcp setup --agent <id>`. These registrations provide Shield's tools and do not enforce policy through hooks.
- Publish Copilot CLI hooks and the OpenCode V1 plugin through Hub. The Copilot CLI agent ID is `copilot-cli`; existing `copilot` installations and commands keep working.
- Support Antigravity CLI 1.5.27 and 1.5.28 and Gemini CLI 0.73.0. Link completed Antigravity and Copilot CLI calls to their decisions in history when the agent supplies a tool-call ID.
- Preview or remove integrations with `shield setup --dry-run` and `shield setup --remove`.
- Recognize Shield hooks stored as encoded PowerShell commands on Windows during setup, repair, and removal.

### Reviews and recovery

- Prepare a Git diff as one Codex `apply_patch` call with the `patch_prepare` MCP tool on macOS and Linux. Shield checks every destination, and Codex applies the edit under its own permissions.
- Review large pack updates by proposal ID, with a link to the full list of changes before approval.
- Retry a pack update in the same MCP connection after its worker stops unexpectedly. Shield diagnostics report worker startup and installation problems.
- Explain why Shield blocked a request that policy allowed, and keep the refusal code and explanation in request history.
- Retry saves on Windows for up to half a second while another program has the file open. Fix Windows log, history, and state handling.

### Downloads

- Sign macOS executables with Developer ID and notarize them.

## 0.79.0

- Review and approve temporary rules, folder access, and pack changes for one conversation in projects using explicit policy. The underlying project policy applies again when the grant expires, the conversation ends, or the reviewed policy changes.
- Choose how an explicit-policy conversation handles Asks and Denies. Shield asks for confirmation before loosening the mode. To load the session tools in an existing integration, run `shield mcp setup`, review the tool permissions, and restart the agent.
- The first explicit-policy session proposal or mode change upgrades the local checkpoint and saves a recovery copy. Use Shield 0.79.0 or later to open the upgraded checkpoint.
- Publish pack-declared Allow, Ask, and Deny permissions for exact MCP tools in Claude Code during reviewed setup or policy activation. Shield uses the active pack profile, preserves user settings, and still checks each call it receives.
- Honor an explicit Shield Allow in Codex's `PermissionRequest` hook for a current MCP connection, so eligible calls can proceed without a separate generic tool prompt.
- Validate multiple pack fixture files in one invocation by repeating `--cases`. The batch report groups results by file in argument order, and existing single-file reports keep their format.
- Keep checked `find -exec wc` file counts working with Baseline 0.21.12 and later while retaining approval for changes to Shield policy files.

## 0.78.0

- Apply project command rules in verified Hub workspace checkouts on macOS and Linux, including rules that use `root: project`. The project's exclusions still apply.
- Check `jq --slurpfile` and `--rawfile` bindings against read policy when used with a supported inline filter.
- Honor bounded `trust_execution` rules for direct literal invocations in Bash and POSIX command lists. Shield still checks each operation and requires current working-directory and environment evidence.
- Resolve `cd` into a folder created by an earlier literal `mkdir` in the same command. Keep using a folder already reached by `cd` after later commands that may change files. A redirect with an unresolved working directory reports `cwd-unresolved`.
- Explain which path and location requirement caused a command refusal when Shield can verify and safely display them. When an interpreter command needs review only because it is chained, suggest a separate invocation if policy allows it on its own.
- Keep unrelated policy proposals pending on the same MCP connection. A proposal can replace one for the same rule, pack, or access path, or name a proposal to replace. Shield identifies the replacement and reports when a withdrawal finds an already closed proposal.
- Name the pack, required version, and running version when a permission pack needs a different Shield version. Diagnostics explain when to restart, reconnect, or update Shield.
- Compare published asset digests with verified build artifacts when resuming a release with a saved workflow run.

## 0.77.2

- Fix false `codex-prefix-unverified` refusals in projects enrolled before 0.77. A missing `.codex/rules/shield.rules` file grants no prefixes, and projects that already recorded this migration state recover on their next request without another setup.
- Run policy-allowed Codex shell commands covered by a published prefix when the hook omits its working directory. Shield evaluates these commands in the session folder and still refuses covered requests that require approval or cannot be fully parsed.

## 0.77.0

- Always let agents read and write the project folder, its verified Hub-managed worktrees and their writable working files under explicit project policy, and read their read-only working files, as legacy policy does. Read and write rules in packs and custom rules include these folders without an `access_paths` entry; a `.` entry stays valid and changes nothing. Read and write exclusions and Shield's protected files still take precedence.
- An explicit policy that granted the project only for reading, such as `read: [.]`, now also allows writes inside the project that no rule decides. Add project-relative `deny_write` entries for folders that must stay read-only.
- Let Claude Code auto mode decide ordinary policy Asks by default. Set `claude_auto_mode_review: true` in `.shield/config.yml` to keep Shield's refusal and in-session approval for those Asks. Reads of agent settings that may hold credentials and Git commands that may replace the policy files are always refused in auto mode with in-session approval.
- Publish Codex prefix rules again in explicit project policy. Shield writes `.codex/rules/shield.rules` from the prefixes declared by active Allow rules in selected packs and custom rules, and checks requests a running Codex session may still cover with earlier prefixes. If a migrated project is missing the file, review and confirm `shield mcp setup`, then restart Codex. Set `publish_codex_prefixes: false` in `.shield/config.yml` to keep the file absent.

## 0.76.0

- New projects use explicit project policy with declared read and write roots and path exclusions. For an existing legacy project, run `shield policy migrate --dry-run --json` to preview the changes, then run `shield policy migrate` to review and confirm them. Restart Codex after migration so it reloads the permission rules.
- Migrated projects keep their permission packs and authored rules. Review the declared roots before confirming migration, since legacy project session modes and batch session grants no longer apply.
- Let permission packs accept the verified Gate main checkout for a `/project` field in a Hub-managed worktree. The rule must declare `field-path-main-checkout-v1` and set `accept: verified_main_checkout` on the field selection.
- Include the folders added or removed by each folder-access change in `policy_propose` summaries, with a count when additional folders appear in the confirmation form.
- Fix a startup race that could make a new background process report that another instance was already running while a client checked its status.
- Build Shield from a Cargo workspace organized by capability. The release still ships one `shield` executable per target.

## 0.75.0

- Keep eligible Shield MCP sessions connected across compatible updates from the same installer. Finish pending work before Shield switches to the new worker. Reconnect Shield MCP or restart the agent when upgrading a session started before worker update support or when the connection contract changes.
- Require Shield approval for pending Ask decisions in Claude Code auto mode. Eligible requests can use the in-session approval form for one identical retry.
- Explain which step failed when a native hook cannot read, authorize against, or write project state. Refusals identify causes such as a full disk, and `shield doctor` checks whether it can write the project's Shield state.
- Show which policy proposal check failed, the expected and actual decisions, and the deciding rule and unmet requirement when available. Stale reviews explain how to prepare a fresh proposal with a new idempotency key.
- Name the environment variables that need review under the deciding command rule while keeping their values out of the guidance.
- Account for Wget2 startup configuration when evaluating `wget` in native hooks. Requests with applicable startup configuration are reviewed against command rules.
- Verify the Gate main checkout associated with a Hub-managed worktree when checking supported rebase and fast-forward-only merge requests.
- Treat a pathless `rg` content search with verified piped input as a standard-input search. File listings, explicit paths, and pattern or ignore files keep their filesystem checks.

## 0.74.0

- Choose a Shield session mode through the agent or a Hub preset to control how the session handles approval requests.
- Recognize verified Hub-managed worktrees in project read and write scopes, using the live checkout registration to verify each worktree.
- Check where a command's executable resolves and how explicit environment assignments reach the launched command when a rule declares those checks.
- Match bounded operand patterns after a literal script or subcommand, and keep reviewed directory changes and checked file searches working with Baseline 0.21.4.
- Apply repository path rules after supported Git working-directory switches, allow user-home paths in custom rules, and distinguish verified-absent paths from unchecked operands.
- Name the policy file and rule behind invalid-policy refusals, and keep request history complete during bursts of native hook activity.
- Build and publish six native archives through GitHub Actions. Linux archives are signed and verified with the existing Canonic release key.

## 0.67.0

- Keep `cd DIR && …`, `git -C DIR`, `npm --prefix DIR` and other declared directory options, and checked `find -exec … wc` batches, working with Baseline 0.21.4.
- Let a `trust_execution` rule use patterns for bounded operands after a literal script or subcommand. A rule for `node scripts/release.mjs` can match `acme/pack@1.2.3` with a regex, and `python3 -m unittest` can match suite names the same way. With an empty or option-only prefix, an options grammar still needs an `argument_paths` check for existing project files before its operands can use patterns.

## 0.66.1

- Keep `git -C DIR --git-dir=… --work-tree=… log` working when a pack declares `--git-dir` and `--work-tree`. Shield applies leading `git -C` folder switches and keeps the options after them as written, so the Git pack's repository-path rules decide the command in `DIR`. A `--git-dir` or `--work-tree` before `-C` still keeps the command as written.

## 0.66.0

- Let packs declare `git --git-dir` as a selector directory option (`paths: selector`), used together with `git --work-tree` declared as `paths: unchanged`. Shield matches `git --git-dir=meta/acme/.git --work-tree=. archive HEAD` as `git archive HEAD` in the same folder when the Git folder is an existing folder inside it, outside `.shield`, and the work tree is that folder. A link, Git file, `commondir` or `objects/info/alternates` entry pointing elsewhere, a missing folder, another work tree or a mix with `git -C` keeps the command as written.
- Let argv rules allow explicit shell environment assignments with `requirements.command_environment` (`command-environment-v1`). Each declared variable takes an `exact` value or a path `within: {root: read}`, so one rule covers `ACME_MODE=fixture acme test`, `env ACME_MODE=fixture acme test` and plain `acme test`. Undeclared names and other values use `on_unmet`; expansions and unsupported `env` options keep their own review.
- Report MCP `policy_propose` task failures with their cause, a `data.code` and the recovery step. Shield checks a rule's contract, patterns, portability and access paths before creating a task, so an invalid change returns `invalid_input` at once instead of a task that fails later.
- Match whole joined text with `{exact: [repos/, {var: repository}]}` (`variable-exact-parts-v1`), so a pack can allow `repos/acme/web` without also allowing `repos/acme/web-other`.
- Model `grep PATTERN -A 45 FILE`: an option after the pattern with a separate value is checked like one before it when neither word names an existing path.
- Model the BSD and macOS `ls -T` and `ls -D FORMAT` time formats as plain listings. Because GNU `ls -D` takes no value, Shield also reads letters attached after `-D` and a next word starting with `-` as options, so `ls -lDR` is checked as a recursive listing, and a `-D` value naming an existing path stays unmodeled.

## 0.65.2

- Keep `cd DIR && …`, `git -C DIR`, `npm --prefix DIR`, `make -C DIR` and other declared directory options working with Baseline 0.21.3. Its catch-all refusal of unclassified commands no longer stops Shield from matching the command as run from that folder, from allowing `cd` into a checked folder, or from checking `node --check` and plain-text reads as file reads. Explicit rules still decide the command as written.

## 0.65.1

- Recognize the final Baseline 0.21.3 release. Its checked `cat`, `head`, `tail` and `wc` readers keep project globs and `find -exec wc -l {} +` batches allowed, and trusted Docker contexts keep their container reads.
- Let `risk_tokens` exceptions accept an attached option value such as `--config=env.RUST_BACKTRACE="1"` when it matches the option's declared `match` selector, the same as the space-separated form. Other attached values still count as risk tokens.
- Allow `ls -R` in approved readable paths. Plain `-R` checks each operand's visible descendants; `-a`, `-A` and, on macOS and BSD, the superuser reach every existing descendant, so an excluded path inside the tree blocks the listing.

## 0.65.0

- Download portable Shield binaries for macOS, Windows and GNU/Linux on x64 and ARM64. Each archive has a SHA-256 checksum, and the Linux archives include Canonic signatures.
- Recognize curl fetches with inline headers that select, cache or conditionally read a response: `Accept`, `Accept-Charset`, `Accept-Encoding`, `Accept-Language`, `Cache-Control`, `Pragma`, `Range`, `If-Range`, `If-Match`, `If-None-Match`, `If-Modified-Since` and `If-Unmodified-Since`. Header names are case-insensitive. Local request rules for loopback endpoints still apply, including when a header repeats.
- Recognize Baseline 0.21.3. Its checked `cat`, `head`, `tail` and `wc` readers keep project globs and `find -exec wc -l {} +` batches allowed. A trusted Docker context allows a program that no Baseline rule classifies; explicit Ask and Deny rules still apply inside the container.

## 0.64.0

- Recognize Docker pack 0.2.1 for checked container reads and trusted Docker
  exec. The pack offers opt-in Codex host access for Docker version queries.
- Show the closed `except_options` grammars in policy confirmations. Packs can
  use `risk-token-exceptions-v1` to exempt a verified whole-command match from
  a risk-token restriction.
- Validate `command_checks` against both active and proposed policy. Recurring
  reviews can link multiple command families and verify their observed variants
  together. Modeled variants from earlier policy remain available for rechecking.
- Default the guided `shield rule add` form to Recurring command for a bounded
  operation and its reviewed variants.
- Accept `--request-path` for pack fixtures that need an explicit request `PATH`.
- Accept `allow_large` and PDF `pages` in native Claude Code Read hooks and
  evaluate the same file path with either option.
- Apply loopback fetch rules in agent policy previews with protected path
  scope, and recognize bracketed IPv6 loopback URLs in shell fetches.
- Restore container filesystem checks for stock Baseline 0.21.1 and 0.21.2
  readers on reviewed Docker contexts. Check supported `cat` reads in a new
  container without mount or device options when the reviewed Docker pack
  allows the run without `--context`.
- Include stable codes in native hook refusal messages, including
  `unsupported-shell` and runtime authorization failures.
- Let ordinary Gate staging and status follow policy for shared `.shield`
  files. Check protected paths in Git and Gate force-staging selections.
- Check the project write targets of `supabase migration new` and add
  `supabase-test-db-v1` for reviewed local Docker database tests.
- Add `trust_execution` for reviewed Allow rules that cover bounded commands
  that run code (`trust-execution-v1`). Rules can require existing regular file
  operands or option paths (`argument-path-file-kind-v1`) and check that named
  environment variables are unset or empty (`environment-unset-or-empty-v1`).
- Support `agents.codex.trust_project_node_scripts` for scoped project Node
  script rules that also publish a Codex prefix (`project-node-scripts-v1`).
- Filter MCP `rule_list` by `pack_selector` and report the resolved server as
  `mcp_match.server` in MCP policy previews.
- Resolve GNU Make `-C` and `--directory` switches in order and check the
  remaining declared argument paths from the final directory.
- Explain unquoted grep file filters in shell rewrite guidance and show the
  quoted form that passes the wildcard literally to grep.
- Inspect literal `sed -e` scripts in order, including repeated expressions
  in macOS in-place edits. Apply the same checks to input, output and backup
  paths as for positional sed scripts.
- Initialize fresh projects through MCP with an in-session human review, then
  use normal policy tools on the same connection. Guide combined Hub and Shield
  setup through initialization, registration, publication and enforcement checks.
- Accept digit-leading MCP aliases such as `1password-mcp` while retaining
  namespace collision and scope checks.
- Report paused enforcement as disabled even when hooks are installed, and
  distinguish configured hooks from verified live interception in setup reports.
- Point agents blocked by `.shield`, protected runtime state or cache guards
  to Shield MCP tools for inspection and reviewed policy changes.
- Recognize curl GET and HEAD probes with an `Accept` header or multiple
  stdout or `/dev/null` outputs. Every destination still receives a web check.
- Apply existing fetch rules to curl `--noproxy 127.0.0.1` and `--noproxy '*'`
  when `-q` comes first, every URL targets literal `127.0.0.1`, and redirects
  are disabled.
- Let a reviewed local HTTP rule opt into hostname resolution for one local
  development endpoint, with method and JSON-RPC selectors for workspace MCP
  diagnostics.

- Add `variable-list-branches-v1`: a precondition's `requires_any` branch that
  splits a list variable or uses it as a joined prefix part is repeated once per
  item, so a setting such as several `OWNER/REPO` values keeps each value's
  components paired. Copies count against the 16-alternative limit at the
  list's `max_items`. A string bound to a list variable reads as a one-item
  list, so a pack release that turns a string setting into a list keeps
  existing bindings.

- Include pinned direct packs in status/list update availability and CLI/MCP
  notices. Replace `pack_updates.excluded_pinned` with `direct_total`, and report
  “No direct pack selections to check.” when the inspected scope has none.
- Make explicit pack updates include pinned selections, preserving profiles and
  pin mode at the reviewed versions. Exact update versions and recovered
  project-file selections no longer require a separate reinstall workflow.
- Avoid rebuilding unchanged guided-installation settings and preparing complete
  evaluators merely to read dependency metadata during pack acquisition.
- Recognize curl GET query parameters passed with `-G --data-urlencode`, keeping
  file-backed data outside the fetch model and retaining web/output boundaries.
- Model sed regex addresses and ranges across reads, edits and named file
  operations so Baseline can allow supported scripts while execution forms
  still require review.
- Give recurring web Asks a concrete reusable-allowance route in completion
  feedback, with project routing and existing-rule inspection before review.
- Model Base64 stream transformations and their input/output file paths, allowing
  baseline coverage without granting access to protected files or executing
  decoded content.
- Add `graphql-subtree-v1` for query-root models that verify root arguments and
  allow all nested selections. Prepared GitHub pack 0.8.0 uses this capability
  for its root-only repository boundary; activation requires a reviewed pack update.
- Accept structurally valid object argument literals in query classification
  under `graphql-v1`. This also affects existing installed classification-only
  rules, including unscoped GitHub 0.7.1 queries: those reads can receive the
  listed-read decision instead of raw-API review after an engine update alone.
  Existing finite selection models retain their restrictions.
- Refuse `$endCursor` nested inside an object literal when using `--paginate`,
  for both classification-only queries and query-root subtrees.
