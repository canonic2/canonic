# CLI reference

<a id="hub-cli-reference"></a>

Use `hub --help` to see the commands in your installed version and
`hub process run --help` for a command’s full options.

## Find a command

| To do this | Use | Details |
| --- | --- | --- |
| Create or inspect a workspace | `hub workspace create feature --from HEAD` · `hub workspace show -w feature` | [Workspaces](workspaces.md) |
| Read the goal and plan | `hub task show -w feature --section summary` | [Tasks](task.md) |
| Run a configured target | `hub process run web -w feature` | [Services and commands](processes.md) |
| Run a one-off command | `hub process exec -w feature -- /bin/pwd` | [Exec](commands.md#exec) |
| Run a command across the project | `hub process exec --all-workspaces -- /bin/pwd` | [Exec across one project](commands.md#exec-across-one-project) |
| Open a workspace terminal | `hub shell -w feature` | [Shells](commands.md#shells) |
| Check a workspace’s services | `hub process list --running -w feature` · `hub process url -w feature` | [Inspect a run](processes.md#inspect-without-keeping-a-manager-alive) |
| Read an agent's screen | `hub agent read EXECUTION_ID --rendered` | [Read an agent's terminal](agents.md#read-an-agents-terminal) |
| Follow an agent | `hub agent watch EXECUTION_ID` | [Follow an agent](agents.md#follow-an-agent) |
| Answer an agent in its terminal | `hub agent attach EXECUTION_ID` | [Start an agent](agents.md#from-an-mcp-client) |
| Stop one execution | `hub process stop --execution EXECUTION_ID` | [Stop services and commands](processes.md#stop-services-and-commands) |
| Validate the project configuration | `hub config check` | [Project configuration](configuration.md) |
| Approve or decline the project's checkout commands | `hub hook approve` | [Approve command hooks](hooks.md#approve-command-hooks) |
| Connect the project’s agents | `hub setup` | [Set up Hub and your agents](agent-configuration.md) |
| Find your project and workspace | `hub status` | [Where am I?](workspaces.md#see-where-you-are) |
| See where agent tokens and time went | `hub report summary --last 7d` · `hub report compare --by agent claude codex` | [Summarize, compare and benchmark runs](agents.md#summarize-compare-and-benchmark-runs) |
| Stop a build on an agent regression | `hub report benchmark --baseline FILE --max-token-regression-pct 15 --check` | [Summarize, compare and benchmark runs](agents.md#summarize-compare-and-benchmark-runs) |
| Export agent runs | `hub report export --last 30d --format csv` | [Export runs](agents.md#export-runs) |
| Read a saved operation | `hub operation show OPERATION_ID --json` | [Troubleshoot Hub](troubleshooting.md) |
| Check the host and project | `hub doctor` | [Troubleshoot Hub](troubleshooting.md) |
| Lint agent instructions, rules and skills | `hub lint` · `hub lint --path DIR --agent agy` | [Check agent instructions](agent-configuration.md#check-agent-instructions) |
| Check for or install a Hub release | `hub update --check` · `hub update` | [Update Hub](installation.md#update-hub) |
| See which version manages this project | `hub manager status --json` | [Check which build is in use](installation.md#check-which-build-is-in-use) |
| Find a bundled guide | `hub docs list` · `hub docs read README.md` | [Bundled documentation](mcp.md#bundled-documentation) |

Here `feature` is the workspace name and `web` is a target in `hub.yml`.
Use the execution and operation IDs returned by Hub for `EXECUTION_ID`
and `OPERATION_ID`. The stop command takes the execution ID. Its
corresponding operation ID is for inspecting progress and outcomes.

## Select the project and workspace

Hub discovers the project from the current directory or the link in a
workspace checkout. Use `--project PATH` to select another project.
On commands that act on one workspace, `-w` (`--workspace`) accepts its
ID, unambiguous name, or a `project#name` address. Without `-w`, those
commands use the workspace containing the current directory.

```sh
hub --project /path/to/acme workspace show -w feature
```

On commands that accept `-w`, `--project` selects only the project, even when
`PATH` is a workspace's checkout. Add `-w` to choose the workspace, or run the
command from its checkout. If Hub refuses the name, see
[when a name doesn't select a workspace](workspaces.md#when-a-name-doesnt-select-a-workspace).

Use `--config PATH` to select the project configuration and
`--agent-config PATH` to select the agent configuration marker.
Relative override paths resolve from the directory you run Hub in.
See [configuration locations](configuration.md#choose-where-the-configuration-lives)
and [agent configuration locations](agent-configuration.md#configuration-locations).

## Read command results in scripts

Most commands that accept `--json` return a versioned envelope. Read `data`
after an `ok: true` result, and inspect `error.code` and `error.context`
on a refusal. `hub report benchmark --check` exits with status 1 when a
group fails, with or without `--json`. For an operation that continues past the initial reply,
keep the returned operation ID and check its phase. For a stop, check
`data.stop_outcome` to tell whether cleanup finished.

```sh
hub workspace show -w feature --json
hub operation show OPERATION_ID --json
```

`hub config schema` emits raw JSON Schema. Following logs with `--json`
emits newline-delimited JSON. Use [Paged results](pagination.md) for cursor
handling and [Command exit status](commands.md#output-exit-status-and-ctrlc)
when running child commands.
