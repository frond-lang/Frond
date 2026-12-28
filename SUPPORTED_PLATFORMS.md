# Supported platforms

The native release package contains `fronc`, the Frond standard library, and a
matching LLVM/lld toolchain. The compiler uses the package-relative resources
by default. The limits below apply to the published native compiler package.

| Operating system | Architectures and target triples | Minimum system | Link/runtime requirements |
| --- | --- | --- | --- |
| Linux, glibc | x86_64 `x86_64-unknown-linux-gnu`, aarch64 `aarch64-unknown-linux-gnu` | glibc 2.28 | LLVM and lld need `libstdc++.so.6` with `GLIBCXX_3.4.22` and `CXXABI_1.3.11`, plus `libgcc_s.so.1`. |
| macOS | x86_64 `x86_64-apple-darwin`; arm64 `aarch64-apple-darwin` | macOS 11.0 | Package includes a checksummed `libSystem.tbd` linker interface and matching LLVM dylib. Programs use the host system runtime. |
| Windows | x86_64 `x86_64-w64-windows-gnu`; arm64 `aarch64-w64-windows-gnu` | Windows 10 22H2 or later | GNU ABI package includes the native lld link view and required startup/runtime archives. |

Linux musl is not a native release target. Its Rust-host test remains a manual
maintenance job. Cross-target builds and development overrides may need an
explicit `FRONDC_TOOLCHAIN` and `--std` path.

## Release verification

Each supported target must pass the full CI matrix, the matching package's
checksum and extraction checks, a clean-room compile/link/run with `FRONDC_*`
lookup variables unset, and the platform-specific link-view checks. A green run
from an earlier commit does not establish support for a later source revision.
CI uses the extracted compiler as the seed for a fresh native bootstrap.
For each target the source, package and extracted-seed builds must reach
the same fixed-point object SHA-256.
The archive verifier inspects the compiler, LLVM library, lld and the linked
smoke program. On Linux it checks the ELF architecture and the glibc and libstdc++ symbol
versions with `readelf`. Both Linux jobs also run the extracted package in a
pinned UBI 8.10 container with glibc 2.28. The compiler must compile, link and
run a program there without Rust, a system C compiler or network access.
On macOS the verifier checks the deployment target and architecture with
`otool` and `lipo`. On Windows it checks the PE machine type to distinguish
native ARM64 from emulated x64. Running the installed compiler does not
require these inspection tools.

The Linux container shares the runner's kernel. It checks the userspace
baseline. Release qualification still requires running the package and the
program it produces on macOS 11 and Windows 10 22H2 for both architectures.
See the [current migration checks](https://github.com/frond-lang/Frond/pull/15/checks)
and the [Stage 4c assessment](frondc/STAGE4C_RETIREMENT_ASSESSMENT.md).

## Native seed for releases

The first release after this ABI transition must use the release workflow's
`transition_host` option because the published `v0.3.0-beta` seed predates the
current ABI. After publishing that compatible native release, set the
repository Actions variable `FROND_NATIVE_SEED_TAG` to its tag. Ordinary CI
and release jobs verify that seed's archive checksum, package manifest,
link-view and standalone compiler before using it. An explicitly supplied
compatible `seed_tag` on a manually dispatched release takes precedence.
