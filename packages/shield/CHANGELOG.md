# Shield changelog

## 0.73.0

- Choose how Shield handles approval requests for an agent session. Use `shield session mode` to inspect or change the mode, or select a mode in a Hub preset. Use `shield session grant` in place of `shield session-grant`.
- Recognize verified Hub-managed Git and Gate worktrees when applying project read and write rules. Shield also recognizes MCP aliases Hub published for the checkout.
- Apply project read rules to the checkout by default. Use `deny_read` to exclude paths. Commands run from explicitly approved external write roots can use that root for command rules that refer to the project.
- Let Ask and Deny rules check the resolved location of an executable before making a decision.
- Evaluate supported literal environment prefixes and `env` invocations against the launched command. Loader, startup and pack-declared code variables still need review unless a rule covers their values.
- Keep reviewed directory switches, `find -exec` batches and container reads working with compatible Baseline updates. Baseline 0.21.7 allows web searches outside its Strict profile unless a custom rule decides the request first.
- Keep the working directory in pipeline stages when sibling commands cannot change the filesystem or the stage reads only from standard input.
- Allow absolute paths in custom rules, and match home-relative executable selectors against the installed executable's path.
- Handle supported Git working-directory switches together with explicit repository paths, and route index-only restores of explicit policy paths through exact approval.
- Let an otherwise approved file read reach a verified-absent operand so the command can report it missing. When an operand cannot be checked, name it in the refusal where possible.
- Name the policy file and rule behind invalid-policy refusals when Shield can identify them.
- Preserve request history during bursts of native hook activity.
- Keep `curl -q` fetches eligible for web rules when the invocation skips startup configuration and does not read a netrc file.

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
