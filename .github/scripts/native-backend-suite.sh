#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../../.."

# The collection and runtime suite has nearly as many cases as the other
# suites combined. Each suite builds in its own directory, so the two groups
# can run concurrently without sharing object files or AST caches.
runtime_log="$(mktemp)"
trap 'rm -f -- "$runtime_log"' EXIT
bash tests/scripts/native_slice6e.sh >"$runtime_log" 2>&1 &
runtime_pid=$!

status=0
for suite in \
  native_slice0.sh \
  native_slice1.sh \
  native_slice2.sh \
  native_slice3.sh \
  native_slice4.sh \
  native_slice5.sh \
  native_slice6.sh; do
  echo "::group::$suite"
  bash "tests/scripts/$suite" || status=1
  echo "::endgroup::"
done

wait "$runtime_pid" || status=1
echo "::group::native_slice6e.sh"
cat "$runtime_log"
echo "::endgroup::"

echo "::group::await_loop_battery"
bash tests/scripts/await_loop_battery.sh 30 || status=1
echo "::endgroup::"
exit "$status"
