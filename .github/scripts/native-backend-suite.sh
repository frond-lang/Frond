#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../../.."

for suite in \
  native_slice0.sh \
  native_slice1.sh \
  native_slice2.sh \
  native_slice3.sh \
  native_slice4.sh \
  native_slice5.sh \
  native_slice6.sh \
  native_slice6e.sh; do
  echo "::group::$suite"
  bash "tests/scripts/$suite"
  echo "::endgroup::"
done

echo "::group::await_loop_battery"
bash tests/scripts/await_loop_battery.sh 30
echo "::endgroup::"
