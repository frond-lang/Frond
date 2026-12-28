#!/usr/bin/env bash
# Use the same UBI 8.10 image index for x86_64 and aarch64. Only the
# extracted package is mounted. The build runs without network access.
set -euo pipefail
package="${1:?verified package directory required}"
target="${2:?native target required}"
image=registry.access.redhat.com/ubi8/ubi@sha256:4d3ec8c2caa9f3ae0fb31926c6d8791158ffb2ff80adb953ab558d6e1405bf0d

docker run --rm -i --network none --user "$(id -u):$(id -g)" \
  --mount "type=bind,source=$package,target=/opt/frond,readonly" \
  --workdir /tmp --env HOME=/tmp --entrypoint /bin/bash "$image" -s -- "$target" <<'BASELINE'
set -euo pipefail
test "$(uname -m)-unknown-linux-gnu" = "$1"
test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.28"
for tool in cargo rustc gcc clang; do
  if command -v "$tool" >/dev/null; then
    echo "unexpected build tool in baseline image: $tool" >&2
    exit 1
  fi
done
cat > Main.frond <<'SOURCE'
import std.io.Console.{println}
fun main(): void { println("Frond on glibc 2.28") }
SOURCE
/opt/frond/bin/fronc native Main.frond
test -s Main.o
./Main > result.txt 2> errors.txt
test ! -s errors.txt
test "$(cat result.txt)" = "Frond on glibc 2.28"
echo "glibc 2.28 package compile, link and run passed for $1"
BASELINE
