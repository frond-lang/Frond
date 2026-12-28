# Stage 4c Rust host retirement assessment

## Decision

Stage 4c remains open for this runtime ABI migration. The published `v0.3.0-beta` native seed cannot compile the current ABI-manifest source. A green run for the earlier `1cd9e42` revision therefore does not validate this change. Its [CI run](https://github.com/frond-lang/Frond/actions/runs/51797929450) is useful baseline evidence only.

The migration CI has an explicit transition bootstrap. The Rust host creates a temporary current-format `.fndo` artifact, then `native_selfhost.py` uses it to produce the first native compiler. The fixed-point, self-check, startup, negative, backend, memory/LXR and functional gates run on native compiler generations. Each platform job exports its final native compiler as a seed, calls `build-native-release.py --seed-fronc`, and extracts, verifies and clean-room tests that platform's archive. Rust differential-oracle and current-format `.fndo` maintenance remain separate from those native gates.

For the first compatible release, manually dispatch Release with `transition_host=true` at the reviewed commit. Once published, set `FROND_NATIVE_SEED_TAG` to that release tag. CI then skips the Rust bootstrap and uses the verified package to start generation one. Ordinary releases use the same setting or a manually selected `seed_tag`.

## Verification history

Read the [current PR checks](https://github.com/frond-lang/Frond/pull/15/checks)
and the verification table in [PR #15](https://github.com/frond-lang/Frond/pull/15)
for the candidate compiler SHA, companion tests SHA and per-target job links.
The following results apply only to the revisions named here.

| Check | Status | Scope |
| --- | --- | --- |
| Rust release tests at `8a21f01` | Passed locally, 57/57 with wide 1.7 and 1.8 | Windows x64, two documentation tests ignored |
| Native self-hosting at `8a21f01` with tests `43201dd` | Passed locally | Windows x64, matching generation 2 and 3 object files, zero self-check errors, Unicode startup arguments at O0 and O2 |
| Native suites at `8a21f01` with tests `43201dd` | Passed locally | Windows x64, 107 projects, 87 negative cases, 8 backend suites, 8 LXR configurations, worker and fallback contracts, multiheap checks |
| Native package at `8a21f01` | Passed locally | Windows x64, archive and per-file SHA-256, isolated compile, link and execution, native bootstrap and all 107 projects from the extracted package |
| Six-platform CI and archive checks | Passed in [run 52184723095](https://github.com/frond-lang/Frond/actions/runs/52184723095) at `2bffdaf` with tests `c094532` | Linux, macOS and Windows, x64 and arm64 |
| Minimum-version OS verification | Incomplete | Hosted macOS and Windows runners do not exercise the declared minimum OS versions |

The Windows x64 source and package builds at `8a21f01` reached object SHA-256
`d86b4f7772eb2e1b474c137d2411653b19610d0a2cd74d762eca804501c367e1`.
At `3836485`, the Windows x64 source build, native-seed package build and
Rust-host transition package all reached `d3a6de1e72547dd31b2090e5aa8c5a993f0a29f47c4b3400b3852923b557c748`.
Both candidate revisions also passed the Unicode-project and archive checks.
The earlier six-platform run at `2bffdaf` predates extracted-seed testing and
the O0 tail-recursion gate.

## Candidate checks

Each runner starts a fresh three-generation bootstrap with the extracted compiler, standard library and toolchain. CI requires the source build, package build and extracted seed to reach the same object SHA-256 on that target. The extracted-seed gate runs without a Rust host argument and includes the negative and startup checks. The extracted compiler runs the complete functional suite using the package's own standard library. On non-Windows hosts the `llvm_smoke` project reports its Windows COFF check as a platform exclusion. The published-seed rollout still requires a compatible release tag.

Both self-host checks build an absolute Unicode entry path from outside its project, verify manifest and sibling-module lookup, check the qualified type name and run the correctly named program. The clean-room archive check also compiles an ASCII entry filename under a Unicode directory with spaces.

The map stress gate keeps all 20,000 insert/get/remove cycles. Its O2 stress execution has a longer time limit on Windows and macOS. The 12,291-row `69_record_pages` O2 stress execution also gets a longer macOS limit after a hosted Intel run exceeded 300 seconds. All other fixture executions and compilation keep their original guards.

The ABI generator normalizes embedded source line endings. Its regression gate regenerates the provider and bootstrap manifest from both LF and CRLF source trees and compares each output with the checked-in files. This covers the generation-one consistency failure reported by Linux CI for `f402c9c`.

The compiler also embeds runtime and standard-library source text outside the ABI provider. Its bundle writer normalizes that text before hashing and storing it. The full native gate rebuilds the compiler object using the other checkout line ending and compares its SHA-256 with generation 3.

The archive check inspects the packaged compiler, LLVM library, lld and linked smoke program. It enforces the Linux glibc and libstdc++ symbol limits, the macOS deployment target and the Windows PE architecture. Each Linux archive must also compile, link and run a program in a UBI 8.10 container with glibc 2.28. Minimum-version macOS and Windows systems still require separate execution tests.

## CI responsibilities

| Responsibility | Workflow |
| --- | --- |
| Native fixed point, source self-check, startup, functional, negative, backend and memory/LXR gates | `.github/workflows/ci.yml`, six-platform matrix |
| Current native distribution, archive extraction and clean-room check on all six targets | Each platform job in `.github/workflows/ci.yml` |
| Rust unit tests and differential oracle | `.github/workflows/rust-maintenance.yml`, scheduled and manual |
| Current `.fndo` schema/ABI checks and Rust source/artifact arithmetic at O0 and O2 | `.github/workflows/maintenance-fndo.yml`, manual |
| Linux musl Rust-host coverage | `.github/workflows/maintenance-musl.yml`, manual |
| Published native releases | `.github/workflows/release.yml`; native seed by default, explicit host-transition input for the ABI migration release |

The host-built `.fndo` is temporary bootstrap transport. It is not packaged, published, or considered a supported release artifact. All native release gates after generation one run through `fronc`.

## `.fndo` compatibility decision

The cross-release compatibility window ended with publication of `v0.3.0-beta` on 2026-12-25. The Rust host continues to check only current schema 8 / ABI v1 artifacts in manual maintenance. It rejects unsupported schemas and ABIs. This is current-format maintenance, not a cross-release compatibility promise. See [`FNDO_COMPATIBILITY.md`](FNDO_COMPATIBILITY.md).

## Release facts

- The repository source license is MIT. LLVM/lld and separately distributed runtime assets keep their own licenses.
- Supported release targets remain Linux x86_64/aarch64, macOS x86_64/arm64 and Windows x86_64/arm64. Declared runtime floors and link requirements are listed in [`SUPPORTED_PLATFORMS.md`](../SUPPORTED_PLATFORMS.md).
- The declared minimum OS versions have not yet been exercised on every minimum-version system.
- Changelog and compatibility-window status are documented in [`CHANGELOG.md`](../CHANGELOG.md) and [`FNDO_COMPATIBILITY.md`](FNDO_COMPATIBILITY.md).

## Exit criteria

1. Run the candidate commit through all six native CI targets and check the archived compiler as a native seed.
2. Extract each target archive, verify its checksum and `MANIFEST.sha256`, and compile, link and run a clean-room program with `FRONDC_*` lookup variables unset.
3. Verify target-specific link-view assets, including Windows ARM64 startup/runtime archives and macOS compiler builtins.
4. Record the compiler and tests commit IDs, job links and object hashes in the candidate PR. Recheck them after a change to either repository.
5. After publishing the first compatible native transition release, set `FROND_NATIVE_SEED_TAG` and recheck all six platforms with the native-only bootstrap.
6. Keep the Rust oracle and `.fndo` maintenance jobs available without making them substitutes for native release checks.

Do not declare Stage 4c complete or a stable release ready until the six-platform checks pass for this source revision and the minimum-system support statement has a reviewed validation basis.
