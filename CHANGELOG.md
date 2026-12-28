# Changelog

Notable changes are listed here. Release artifacts and their checksums are
published on the [GitHub releases page](https://github.com/frond-lang/Frond/releases).

## Unreleased

- Consolidate compiler-owned target primitives under the versioned `runtime/abi`
  source manifest and keep the ABI facade outside the public standard library.
- Normalize embedded ABI and target runtime sources so LF and CRLF checkouts
  produce the same bootstrap manifest, source provider and compiler object
  for a given target.
- Fix native method lowering for explicit `this.field` access, signed integer
  literal range checks, nullable generic iterator elements, namespace-method
  arity diagnostics, and qualified type-name method-call diagnostics.
- Align native negative diagnostics for conflicting imports, ABI-only
  declarations, private standard-library members and unknown qualified types.
- Bound type inference retries for nested method calls. A missing import in an
  awaited call now reports the failed lookup once without exhausting memory.
- Preserve Unicode project paths and filenames when discovering `Root.toml`,
  loading sibling modules, resolving types and naming native outputs.
- Use the documented `out` directory and O2 optimization defaults in the Rust
  host when `Root.toml` omits the entire `[build]` section.
- Preserve scalar tail calls at O0 and avoid runtime cancellation guards for
  synchronous closures in programs that do not start concurrent tasks.
- Recognize divergence through a literal conditional's reachable branch, and
  keep unreachable-code warnings consistent with the Rust semantic oracle.
- Make the six-platform default CI run native functional, negative, backend,
  memory/LXR, fixed-point, and distribution gates on the current self-hosted
  compiler. A temporary Rust-host artifact supplies the first compiler during
  the runtime ABI transition because the published seed predates that change.
- Include the pinned macOS system-library linker interface in native packages,
  verify its SHA-256, and ship the matching upstream license with link-view
  asset licenses.
- Reuse stable LXR block lookups while scanning repeated references, and include
  runtime, relocation, memory-stress and multiheap contracts in the full native
  gate.
- Allow the macOS O2 stress executions of `69_record_pages` and
  `74_map_slots` up to 60 minutes after hosted Intel runs exceeded the default
  execution guard. Keep both fixtures and their full workloads intact.
- Verify native release archives and their external SHA-256 sidecars before
  upload or bootstrap. After the ABI transition release, ordinary CI and
  releases can consume an explicitly selected compatible native seed.
- Require the source compiler, packaged compiler and extracted seed to
  reproduce the same fixed-point object digest on each CI target. Bootstrap
  with the public standard library and ship the matching link-view licenses
  for LLVM-MinGW, Zig and compiler builtins where used.
- Check the Linux symbol versions, macOS deployment targets and Windows PE
  architectures of the packaged compiler, LLVM, lld and linked smoke program.
  Exercise each Linux archive in a glibc 2.28 container without a host compiler.
- Move Rust unit, negative, differential-oracle and current `.fndo` format
  maintenance out of the native release gates. Cross-version `.fndo`
  compatibility ended with `v0.3.0-beta` on 2026-12-25.
- Declare the Frond source repository under the MIT License. LLVM/lld and any
  separately packaged runtime components retain their own third-party licenses.

## v0.3.0-beta — 2026-12-25

- Published native compiler archives for Linux x86_64 and aarch64, macOS x86_64
  and arm64, and Windows x86_64 and arm64.
- Added bundled LLVM/lld assets, per-file `MANIFEST.sha256` checks, and archive
  SHA-256 sidecars.
- Closed the planned `.fndo` compatibility window. Current-schema artifacts
  remain covered by the Rust maintenance tests, with no cross-release promise.
