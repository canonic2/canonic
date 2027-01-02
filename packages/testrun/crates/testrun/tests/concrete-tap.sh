#!/bin/bash
# Compile the production adapter against a host-only XCTest boundary fixture.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
runner="$root/../../../driver-kit/crates/driver-kit-ios/runner/ios"
build="$(mktemp -d "${TMPDIR:-/tmp}/testrun-concrete-test.XXXXXX")"
trap 'rm -rf "$build"' EXIT
xcrun clang -fobjc-arc -fblocks -Wall -Wextra -Wno-unused-parameter \
  -I "$root/tests/fixtures/concrete-tap" -I "$runner" \
  -framework Foundation -framework CoreGraphics \
  "$runner/ConcreteTap.m" "$runner/PointerPath.m" "$runner/RunnerIssueCase.m" \
  "$runner/FocusedInput.m" "$runner/RunnerQuiescence.m" \
  "$root/tests/fixtures/concrete-tap/main.m" \
  -o "$build/concrete-tap-tests"
"$build/concrete-tap-tests"
