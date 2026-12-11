# Skills

Keep a skill under `.hub/skills/<name>/` and publish it to your chosen coding
agents with `hub setup`. Hub currently adapts skills for
Claude Code, Codex, Gemini CLI, Antigravity CLI (`agy`), GitHub Copilot CLI
(`copilot-cli`), OpenCode, and Cursor. It reviews the files before writing, preserves files
edited outside Hub, and records ownership for later updates and removal.

Read [agent configuration](agent-configuration.md) for how `hub setup` chooses
agents and reviews changes; in a project without `.hub/config.yml`, it creates
that file as part of the same review. Publishing a skill runs none of its instructions or scripts.

- [Publish a plain skill](#publish-a-plain-skill) to get the basic layout working.
- [Add variables](#add-variables-and-optional-content) and
  [include supporting files](#select-supporting-files) when the skill needs them.
- [Make private changes](#make-private-changes-and-reset-them) or
  [update a published skill](#update-remove-and-recover).

## Publish a plain skill

Create `.hub/skills/review-changes/SKILL.md`:

```markdown
---
name: review-changes
description: Review a change for correctness and missing verification.
---
Read the changed code and its surrounding contracts. Identify concrete defects
and explain their consequences. Run the smallest relevant verification.
```

The directory and `name` must match: 1–64 lowercase ASCII letters, digits or
hyphens, without leading, trailing or consecutive hyphens. Plain frontmatter
accepts `name`, `description`, `license`, `compatibility`, `metadata`,
`disable-model-invocation` and `user-invocable`.

Without a manifest, ordinary supporting files in the folder are included too.
OS metadata files (`.DS_Store`, `Thumbs.db`, `desktop.ini` and AppleDouble `._*`
files) are ignored during capture. Hidden files and paths are excluded from
implicit publication.
Keep scripts, references and images inside the bundle. Relative Markdown links
must resolve to a published file or a folder containing published files.
Symlinks and source control paths are refused.

```sh
hub setup --agent claude --agent codex --dry-run
hub setup --agent claude --agent codex
```

The dry run reports each skill's result for each agent in
`configuration.skill_outcomes`.

Project-scope destinations:

- Claude Code: `.claude/skills/<name>/`
- Codex, Gemini CLI, and Antigravity CLI (`agy`): `.agents/skills/<name>/` (shared when outputs are byte-identical; incompatible per-host renders refuse)
- GitHub Copilot CLI (`copilot-cli`): `.github/skills/<name>/`
- OpenCode: `.opencode/skills/<name>/`
- Cursor: `.cursor/skills/<name>/`

User-scope destinations (`hub setup --scope user`): `~/.claude/skills/` (or `$CLAUDE_CONFIG_DIR/skills`), `~/.agents/skills/` for Codex and Gemini CLI (or `$GEMINI_CLI_HOME/.agents/skills`), `~/.gemini/antigravity-cli/skills/` for Antigravity CLI, `~/.copilot/skills/` (or `$COPILOT_HOME/skills`) for Copilot CLI, `~/.config/opencode/skills/` (or `$XDG_CONFIG_HOME/opencode/skills`) for OpenCode, and `~/.cursor/skills/` for Cursor.

Many of these native directories are also discovered by other agents. The review lists affected surfaces; a host restriction cannot
isolate two chosen agents that read the same directory. Hub refuses that case.
Choosing a host without a skill adapter also refuses the whole setup
candidate, including its MCP changes. A skill's `agents` restriction does not
solve this when an excluded chosen host reads the same native folder. Disable
the affected skill privately with `skills.<name>.enabled: false` in
`.hub/local/config.yml`, or change your chosen agents with `hub setup --agent`.
Reload the affected host after publication; file verification does not prove
the host has loaded the skill.

## Add variables and optional content

Use `skill.yml` for configurable skills. Create
`.hub/skills/review-changes/skill.yml`:

```yaml
schema_version: 1
name: review-changes
description: Review a change for correctness and missing verification.
agents: [claude, codex]
variables:
  test_command:
    type: string
  security_review:
    type: boolean
    default: false
  review_paths:
    type: list(string)
    default: []
files:
  render:
    - source: SKILL.md.tftpl
      destination: SKILL.md
```

Replace the plain entry with `SKILL.md.tftpl`. Its content is the body only;
the manifest supplies the frontmatter.

An active entry must have a non-whitespace body after rendering. Metadata and
the generated input contract do not count as body content. Supporting templates
may render to empty files.

```markdown
Review the changed code and run `${values.test_command}`.

%{ if values.security_review ~}
Check authentication, authorization and secret handling.

%{ endif ~}
%{ for path in values.review_paths ~}
- Inspect `${path}`.
%{ endfor }
```

Set shared values in `.hub/config.yml`, alongside its existing configuration:

```yaml
schema_version: 1
skills:
  review-changes:
    values:
      test_command: cargo test
      review_paths: [src, tests]
```

A variable without a default requires a value for active publication. Types are
`string`, `boolean`, `number`, `list(string)`, `list(boolean)`, `list(number)`
and `map(string)`. Values resolve from defaults, then shared configuration, then
your private configuration. Values inserted into text are not evaluated again.

Templates use HCL interpolation, conditionals, loops and whitespace strip markers.
`$${` emits literal `${`; `%%{` emits literal `%{`. Available pure functions are
`length`, `join`, `split`, `lower`, `upper`, `trimspace`, `replace`, `contains`,
`sort`, `keys`, `jsonencode` and `yamlencode`. There is no environment, shell,
network or arbitrary file access.

`${include("custom/checklist.md.tftpl")}` includes a fragment from the same
bundle with the current lexical variables. Use it as a complete interpolation;
includes cannot be passed to other functions. Includes retain symbolic argument
references and refuse cycles.

Other context roots are `skill.id`/`skill.name`, `host.id`,
`host.capabilities`, and `project.packages`. A package instance also has
`package.name` and `package.path`. Capability flags are `automatic_invocation`,
`user_invocation`, `argument_substitution`, `supporting_file_arguments` and
`package_scope`. Unknown references are errors.

## Select supporting files

A manifest's file plan is exhaustive. Plain `SKILL.md` is included automatically;
`SKILL.md.tftpl` must appear exactly once in `files.render`, targeting `SKILL.md`
without a condition. Select every other output explicitly:

```yaml
files:
  copy:
    - references/checklist.md
    - scripts/check.sh
  render:
    - source: SKILL.md.tftpl
      destination: SKILL.md
    - source: references/security.md.tftpl
      destination: references/security.md
      when: values.security_review
```

Copy records can also specify `source`, `destination` and `when`. Conditions
run separately for each host and package instance. Links to omitted files
refuse, so condition those links in the entry too. Copied resources retain their
bytes and executable state. Templates, `skill.yml` and `custom/` are authoring
content; they do not ship as native output. Native control sidecars belong to
the adapter and cannot be supplied through the file plan.
Reserved paths are matched across casing variants, including
`agents/OPENAI.yaml` and `AGENTS/openai.yaml`.
For shared output on Unix, Hub preserves the source's owner/group/other execute
bits independently, while retaining the native destination's read/write permissions.

## Invocation inputs and host settings

Invocation inputs are separate from propagation values. For portable skills
across adapters, explicitly choose context mode and declare ordered inputs:

```yaml
arguments:
  mode: context
  items:
    - name: issue
      description: Issue to investigate.
      required: true
```

Hub adds an input contract instructing the agent to ask for missing required
inputs. This relies on agent behavior. Context mode reads the invocation's task
or context and has no argument interpolations.

For Claude native substitution, use `mode: native` and `${arguments.issue}` or
`${arguments.all}` in the entry template. References must be complete
interpolations; conditions and functions cannot inspect future invocation input.
Other adapters have no admitted native substitution mapping, and no adapter substitutes
arguments in supporting files. Those cases refuse. Hub escapes literal Claude
argument tokens separately from symbolic references. Native dynamic commands
and literal session/directory placeholders refuse.

`invocation.automatic` and `invocation.user` default true. Setting automatic to
false writes Claude's, Copilot CLI's, or Cursor's `disable-model-invocation`
frontmatter control, or Codex's `agents/openai.yaml` policy; Gemini CLI,
Antigravity CLI, and OpenCode refuse `automatic: false`. Setting `user: false`
writes `user-invocable: false` for Claude and Copilot CLI; Codex, Gemini CLI,
Antigravity CLI, OpenCode, and Cursor refuse `user: false`. Both false is invalid; use
`enabled: false` to withdraw a skill.

Typed extensions currently admit Claude `argument-hint`, `model`, `context`,
`agent` and `effort`, Codex `interface` presentation fields, Copilot CLI
`argument-hint`, and Cursor `paths`. Codex icons must name selected resource
files. Claude (`allowed-tools`, `disallowed-tools`) and Copilot CLI
(`allowed-tools`) tool permission extensions are recognized as unsupported:
required ones refuse, optional ones are omitted with a note. Unknown fields
refuse even when optional.

An optional `packages: [web, api]` list binds the skill to packages already
declared in `.hub/config.yml`. Each receives its own rendered native instance
on hosts with verified package-scoped directories (Claude Code, Codex, OpenCode,
and Cursor); hosts without verified package-scoped roots (Gemini CLI,
Antigravity CLI, and Copilot CLI) refuse package-bound skills.
Omitting it publishes at the scope root; `[]` selects none. Personal skills
cannot select project packages.

## Make private changes and reset them

Put your settings in `.hub/local/config.yml`:

```yaml
schema_version: 1
skills:
  review-changes:
    values:
      test_command: cargo test review
    invocation:
      automatic: false
```

Private settings can change `values`, `enabled`, `agents`, `packages`,
`invocation`, `description`, `license`, `compatibility` and `metadata`. Lists and
metadata maps replace their inherited values. For structural changes, create a
complete replacement bundle at `.hub/local/skills/review-changes/`; files from
the two bundles are never merged. On Unix, private files require owner-only
permissions, such as `chmod 600 .hub/local/config.yml`.

Private values and output are redacted in review and inspection. The native
files receive your effective content with owner-only permissions on Unix.
Project output still lands in the selected host skill folders (such as
`.claude/skills/<name>/`, `.agents/skills/<name>/`, `.github/skills/<name>/`,
`.opencode/skills/<name>/`, and `.cursor/skills/<name>/`) inside the working tree. Exclude those private output
folders in Git (for example in `.git/info/exclude`) before committing; Hub does
not add ignore entries. To reset, remove the relevant private setting or
replacement, then review and publish:

```sh
hub setup --dry-run
hub setup
```

Personal sources use `~/.hub/skills/`, with optional settings at
`~/.hub/local/config.yml` and replacements at `~/.hub/local/skills/`. Use
`hub setup --scope user` for that independent baseline.

## Update, remove and recover

Edit the source and run `hub setup --dry-run`, then `hub setup`.
Disable or delete a skill to withdraw its owned files. Hub preserves unowned
files and refuses to overwrite independently edited output. Exact matches need
explicit `--adopt` before Hub owns their future removal.
Case- or Unicode-normalization-only resource renames are refused while the old
spelling has a receipt, on every platform. Disable the skill locally and run
`hub setup` to withdraw its old files, then re-enable it and run `hub setup`
again for the new spelling. `--adopt`
does not bypass this check.
Withdrawal removes empty directories within the skill bundle, stopping before
the adapter's `skills/` directory. Directories containing user files stay.

An interrupted publication keeps its accepted bytes in private recovery state.
The next `hub setup` finishes it with those bytes; it does not render changed
source templates. When output changed since, the review offers to discard the
unfinished publication instead, preserving existing native files and
ownership. See [Finish an interrupted publication](agent-configuration.md#finish-an-interrupted-publication).
