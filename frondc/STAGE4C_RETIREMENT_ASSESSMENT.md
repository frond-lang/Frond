# Stage 4c Rust host retirement assessment

## Decision

Stage 4c remains open for this runtime ABI migration. The published `v0.3.0-beta` native seed cannot compile the current ABI-manifest source. A green run for the earlier `1cd9e42` revision therefore does not validate this change. Its [CI run](https://github.com/frond-lang/Frond/actions/runs/51797929450) is useful baseline evidence only.

The migration CI has an explicit transition bootstrap. The Rust host creates a temporary current-format `.fndo` artifact, then `native_selfhost.py` uses it to produce the first native compiler. The fixed-point, self-check, startup, negative, backend, memory/LXR and functional gates run on native compiler generations. Each platform job exports its final native compiler as a seed, calls `build-native-release.py --seed-fronc`, and extracts, verifies and clean-room tests that platform's archive. Rust differential-oracle and current-format `.fndo` maintenance remain separate from those native gates.

The temporary host bootstrap is a migration exception. After a compatible native transition release is published, default CI and release workflows should use that native release as their seed and disable host transition mode.

## Evidence for this source change

| Check | Status | Scope |
| --- | --- | --- |
| Rust host release tests | Passed locally, 56/56; two documentation tests ignored | `cargo test --release` after syncing the current `dev` base |
| Native three-generation self-host gate | Running locally | Windows x64, current Rust-built bootstrap artifact, current source and test scripts |
| Native release-functional, negative, backend and memory/LXR gates | Pending the current local self-host run | Windows x64 |
| Six-platform CI for this source revision | Pending | Linux x64/arm64, macOS x64/arm64, Windows x64/arm64 |
| Six-platform package extraction, clean-room and link-view checks | Pending | Must be run for this source revision |
| Minimum-version OS verification | Not run | Hosted runners do not exercise every declared minimum OS |

Earlier local native logs from before the latest upstream merge are not treated as evidence for the current tree. They are superseded by the run above.

## CI responsibilities

| Responsibility | Workflow |
| --- | --- |
| Native fixed point, source self-check, startup, functional, negative, backend and memory/LXR gates | `.github/workflows/ci.yml`, six-platform matrix |
| Current native distribution, archive extraction and clean-room check on all six targets | Each platform job in `.github/workflows/ci.yml` |
| Rust unit tests and differential oracle | `.github/workflows/rust-maintenance.yml`, scheduled and manual |
| Current `.fndo` schema/ABI checks | `.github/workflows/maintenance-fndo.yml`, manual |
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

1. Run the current commit through all six native CI targets.
2. Extract each target archive, verify its checksum and `MANIFEST.sha256`, and compile, link and run a clean-room program with `FRONDC_*` lookup variables unset.
3. Verify target-specific link-view assets, including Windows ARM64 startup/runtime archives and macOS compiler builtins.
4. Record current commit IDs and results here. Earlier green runs do not satisfy this criterion.
5. After the first compatible native transition release exists, set the release seed default to that release and turn off host-transition mode for ordinary releases.
6. Keep the Rust oracle and `.fndo` maintenance jobs available without making them substitutes for native release checks.

Do not declare Stage 4c complete or a stable release ready until the six-platform checks pass for this source revision and the minimum-system support statement has a reviewed validation basis.
