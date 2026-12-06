#!/usr/bin/env bash
# Print the commit a release tag points to, peeling annotated tags, or nothing
# when the tag does not exist. Needs GH_TOKEN and GITHUB_REPOSITORY.
set -euo pipefail

tag=$1
ref=$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/$tag" |
  jq -c --arg ref "refs/tags/$tag" 'map(select(.ref == $ref)) | first // empty')
[[ -n "$ref" ]] || exit 0

object=$(jq -r '"\(.object.type) \(.object.sha)"' <<< "$ref")
while [[ "$object" == "tag "* ]]; do
  object=$(gh api "repos/$GITHUB_REPOSITORY/git/tags/${object#tag }" --jq '"\(.object.type) \(.object.sha)"')
done
if [[ "$object" != "commit "* ]]; then
  echo "::error::$tag does not point to a commit ($object)." >&2
  exit 1
fi
echo "${object#commit }"
