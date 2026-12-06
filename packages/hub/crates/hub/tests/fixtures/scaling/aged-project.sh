#!/usr/bin/env bash
# Builds an aged project: an ordinary Git repository with Hub project state,
# workspace checkouts and a history of manager-routed commands, as weeks of
# ordinary use leave behind. Scaling tests compare commands on fresh project
# state (--commands 0) with an aged one; labs use the default size.
#
#   crates/hub/tests/fixtures/scaling/aged-project.sh --dir DIR [--hub BIN] [--workspaces N] [--commands N]
#
# DIR must not exist. A debug Hub build is required for HUB_TEST_USER_DIR.
# It receives source/ (state in source/.hub/local/state), workspaces/<name>/
# (the checkouts), and u/ (default per-user state). Each command
# is `hub process exec --json --workspace <workspace> -- /usr/bin/true`, which records an
# operation, an execution and a run. The manager is shut down at the end, so
# the next command starts from the saved journal.
set -euo pipefail

hub=hub
dir=
workspaces=3
commands=300

usage() {
  sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
}

while [ $# -gt 0 ]; do
  case "$1" in
    --dir) dir=$2; shift 2 ;;
    --hub) hub=$2; shift 2 ;;
    --workspaces) workspaces=$2; shift 2 ;;
    --commands) commands=$2; shift 2 ;;
    -h|--help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[ -n "$dir" ] || usage
if [ -e "$dir" ]; then
  echo "$dir already exists; choose a new directory" >&2
  exit 2
fi

mkdir -p "$dir/source" "$dir/workspaces"
dir=$(cd "$dir" && pwd -P)
export HUB_TEST_USER_DIR="${HUB_TEST_USER_DIR:-$dir/u}"
source=$dir/source
state=$source/.hub/local/state

# Runs a command quietly, printing its output only when it fails.
quiet() {
  local output
  if ! output=$("$@" 2>&1); then
    echo "failed: $*" >&2
    echo "$output" >&2
    exit 1
  fi
}

quiet git -C "$source" init -b main
git -C "$source" config user.name Acme
git -C "$source" config user.email acme@example.com
git -C "$source" config commit.gpgsign false
git -C "$source" config maintenance.auto false
git -C "$source" config gc.auto 0
printf 'version: 2\n' >"$source/hub.yml"
mkdir -p "$source/src" "$source/docs"
echo 'application fixture' >"$source/app.txt"
echo 'application source' >"$source/src/main.txt"
echo 'development notes' >"$source/notes.txt"
echo 'application guide' >"$source/docs/guide.md"
quiet git -C "$source" add --all
quiet git -C "$source" commit -m baseline

for ((index = 1; index <= workspaces; index++)); do
  quiet "$hub" --project "$source" --json workspace create "acme-$index" \
    --provider git --path "$dir/workspaces/acme-$index" --branch "acme-$index" --from HEAD
done

for ((index = 1; index <= commands; index++)); do
  workspace=acme-$(( (index - 1) % workspaces + 1 ))
  quiet "$hub" --project "$source" --json process exec --workspace "$workspace" -- /usr/bin/true
done

"$hub" --project "$source" --json manager stop >/dev/null 2>&1 || true

echo "project:  $source"
echo "workspaces: $workspaces (acme-1 to acme-$workspaces), $commands recorded commands"
echo "journal:  $(wc -l < "$state/journal.jsonl" | tr -d ' ') entries since its last compaction"
printf 'try:      HUB_TEST_USER_DIR=%q HUB_TRACE=1 %q --project %q shell --workspace acme-1 -- /usr/bin/true\n' "$HUB_TEST_USER_DIR" "$hub" "$source"
