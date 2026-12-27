# Supported platforms

The native release package contains `fronc`, the Frond standard library, and a
matching LLVM/lld toolchain. The compiler uses the package-relative resources
by default. The limits below apply to the published native compiler package.

| Operating system | Architectures and target triples | Minimum system | Link/runtime requirements |
| --- | --- | --- | --- |
| Linux, glibc | x86_64 `x86_64-unknown-linux-gnu`; aarch64 `aarch64-unknown-linux-gnu` | glibc 2.28 | System C++ runtime must provide `GLIBCXX_3.4.22`. |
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
The current ABI-migration source has not yet completed that six-platform remote
matrix. Hosted runners also do not test every declared minimum OS version, so
minimum-version support remains a release qualification item.
