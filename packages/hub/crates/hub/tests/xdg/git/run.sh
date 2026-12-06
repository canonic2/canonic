#!/bin/sh
# Hub scrubs GIT_* before invoking this test-owned Git boundary.
# Parameter expansion instead of dirname: no extra process on every Git call.
GIT_CONFIG_GLOBAL="${0%/*}/config"
export GIT_CONFIG_GLOBAL
exec git "$@"
