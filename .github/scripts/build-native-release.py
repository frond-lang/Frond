"""Build a standalone native Frond compiler distribution.

The initial release can use the Rust host to create a bootstrap ``.fndo``
seed. Later releases can use an existing native ``fronc`` directly. The
published tree contains the self-hosted compiler, its standard library, and
the target LLVM/lld link view. The final smoke test deliberately removes the
bootstrap environment and runs the packaged compiler from another directory.
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile


def run(command: list[os.PathLike[str] | str], *, cwd: Path, env: dict[str, str]) -> None:
    rendered = " ".join(str(part) for part in command)
    print(f"$ {rendered}", flush=True)
    subprocess.run(command, cwd=cwd, env=env, check=True)


def copy_tree(source: Path, destination: Path) -> None:
    if not source.is_dir():
        raise SystemExit(f"missing distribution input directory: {source}")
    shutil.copytree(source, destination, dirs_exist_ok=True)


def stage_bootstrap_sources(source_root: Path, destination: Path) -> Path:
    """Stage the standard library and compiler-owned sources for bootstrapping.

    The runtime ABI keeps its compiler-relative path in this temporary tree.
    It is embedded in the generated compiler and stays outside the published
    standard library.
    """
    std = destination / "std"
    compiler_sources = destination / "frondc" / "src"
    compiler_sources.mkdir(parents=True, exist_ok=True)
    (compiler_sources / "runtime").mkdir(parents=True, exist_ok=True)
    copy_tree(source_root / "std", std)
    copy_tree(source_root / "frondc" / "src" / "builtin", compiler_sources / "builtin")
    runtime_abi = source_root / "frondc" / "src" / "runtime" / "abi"
    copy_tree(runtime_abi, compiler_sources / "runtime" / "abi")
    # Older seed loaders still resolve the former builtin namespace below
    # --std. Keep this temporary compatibility view for bootstrap generations.
    # It is never copied into the published package.
    copy_tree(runtime_abi, std / "builtin")
    return std


def without_frond_overrides(env: dict[str, str]) -> dict[str, str]:
    return {key: value for key, value in env.items() if not key.startswith("FRONDC_")}


def verify_windows_machine(executable: Path, obj: Path) -> None:
    arch = os.environ.get("RUNNER_ARCH", platform.machine()).lower()
    expected = 0xAA64 if arch in {"arm64", "aarch64"} else 0x8664
    image = executable.read_bytes()
    if len(image) < 0x40:
        raise SystemExit(f"truncated PE executable: {executable}")
    offset = int.from_bytes(image[0x3C:0x40], "little")
    if image[offset:offset + 4] != b"PE\0\0" or offset + 6 > len(image):
        raise SystemExit(f"invalid PE executable: {executable}")
    machine = int.from_bytes(image[offset + 4:offset + 6], "little")
    object_machine = int.from_bytes(obj.read_bytes()[:2], "little")
    if machine != expected or object_machine != expected:
        raise SystemExit(
            f"generation output architecture mismatch on {arch}: "
            f"{executable.name}={machine:#06x}, Main.o={object_machine:#06x}, "
            f"expected {expected:#06x}"
        )
    print(f"Windows {arch} compiler and object architecture verified ({expected:#06x})", flush=True)


def stage_runtime_toolchain(source: Path, destination: Path) -> None:
    """Copy only the runtime assets that fronc loads or passes to lld."""
    suffix = ".dll" if os.name == "nt" else ".dylib" if sys.platform == "darwin" else ".so"
    lld_name = "lld.exe" if os.name == "nt" else "lld"
    required = [
        source / "VERSION",
        source / "lib" / f"llvm{suffix}",
        source / "bin" / lld_name,
    ]
    for path in required:
        if not path.is_file() or path.stat().st_size == 0:
            raise SystemExit(f"missing native runtime asset: {path}")
    copy_tree(source / "linkview", destination / "linkview")
    (destination / "lib").mkdir(parents=True, exist_ok=True)
    (destination / "bin").mkdir(parents=True, exist_ok=True)
    shutil.copy2(required[0], destination / "VERSION")
    shutil.copy2(required[1], destination / "lib" / required[1].name)
    shutil.copy2(required[2], destination / "bin" / required[2].name)
    builtins = destination / "linkview" / "libcompiler_builtins.a"
    builtins_license = destination / "linkview" / "COMPILER-BUILTINS-LICENSE.txt"
    if builtins.is_file() and not builtins_license.is_file():
        sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
        license_source = (
            Path(sysroot) / "lib" / "rustlib" / "src" / "rust" / "library"
            / "compiler-builtins" / "LICENSE.txt"
        )
        if not license_source.is_file():
            raise SystemExit(
                "the packaged link view contains libcompiler_builtins.a, but its license is missing. "
                "Install the rust-src component before building this distribution."
            )
        shutil.copy2(license_source, builtins_license)


def stage_llvm_licenses(source: Path, destination: Path) -> None:
    # LLVM and lld are distributed from the same LLVM monorepo and use the
    # repository's Apache-2.0-with-LLVM-exceptions license. Some slim source
    # checkouts omit a duplicate lld/LICENSE.TXT, so keep one authoritative
    # copy and name both covered components explicitly in the package.
    license_source = source / "llvm" / "LICENSE.TXT"
    license_dir = destination / "licenses"
    license_dir.mkdir(parents=True, exist_ok=True)
    if not license_source.is_file() or license_source.stat().st_size == 0:
        raise SystemExit(f"missing LLVM redistribution license: {license_source}")
    shutil.copy2(license_source, license_dir / "LLVM-PROJECT-LICENSE.TXT")


def stage_link_view_licenses(toolchain: Path, destination: Path) -> None:
    """Publish licenses for separately sourced target link-view assets."""
    license_dir = destination / "licenses"
    license_dir.mkdir(parents=True, exist_ok=True)
    for filename, published_name in (
        ("ZIG-MIT-LICENSE.txt", "ZIG-MIT-LICENSE.txt"),
        ("COMPILER-BUILTINS-LICENSE.txt", "RUST-COMPILER-BUILTINS-LICENSE.txt"),
    ):
        license_source = toolchain / "linkview" / filename
        if license_source.is_file():
            if license_source.stat().st_size == 0:
                raise SystemExit(f"empty link-view license: {license_source}")
            shutil.copy2(license_source, license_dir / published_name)


def write_manifest(output: Path) -> None:
    rows: list[str] = []
    for path in sorted(output.rglob("*")):
        if not path.is_file() or path.name in {"MANIFEST.sha256", ".frond-native-release-staging"}:
            continue
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        rows.append(f"{digest}  {path.relative_to(output).as_posix()}")
    (output / "MANIFEST.sha256").write_text("\n".join(rows) + "\n", encoding="utf-8")


def prepare_output(output: Path, source_root: Path) -> Path:
    if output.is_symlink():
        raise SystemExit(f"refusing a symlink output directory: {output}")
    output = output.resolve()
    marker = output / ".frond-native-release-staging"
    if output == source_root or source_root.is_relative_to(output) or output.is_relative_to(source_root):
        raise SystemExit(f"refusing an output path that overlaps the source tree: {output}")
    if not output.name.startswith("fronc-"):
        raise SystemExit(f"output directory must be named fronc-<target>: {output}")
    if output.exists():
        if not output.is_dir() or not marker.is_file():
            raise SystemExit(f"output exists and is not an incomplete Frond staging directory: {output}")
        if marker.read_text(encoding="utf-8") != "Frond native release staging directory\n":
            raise SystemExit(f"unrecognized staging marker in {output}")
        shutil.rmtree(output)
    output.mkdir(parents=True)
    (output / "bin").mkdir()
    marker.write_text("Frond native release staging directory\n", encoding="utf-8")
    return output


def smoke_test(package: Path, *, target: str, env: dict[str, str]) -> None:
    executable_name = "fronc.exe" if os.name == "nt" else "fronc"
    compiler = package / "bin" / executable_name
    if not compiler.is_file() or compiler.stat().st_size == 0:
        raise SystemExit(f"native compiler was not produced: {compiler}")
    if not (package / "LICENSE").is_file() or (package / "LICENSE").stat().st_size == 0:
        raise SystemExit("the native package is missing the Frond MIT license")
    if (package / "std" / "builtin").exists():
        raise SystemExit("release package still contains std/builtin")
    if (package / "std" / "runtime").exists() or (package / "frondc" / "src" / "runtime" / "abi").exists():
        raise SystemExit("release package still contains runtime ABI source directories")

    # This process must discover std/ and assets/toolchain/ from the compiler
    # path.  In particular, do not let a CI checkout or FRONDC_* variable hide
    # a broken standalone layout.
    isolated_env = without_frond_overrides(env)
    isolated_env.pop("SDKROOT", None)
    with tempfile.TemporaryDirectory(prefix="frond-native-release-smoke-") as raw:
        work = Path(raw)
        source = work / "Main.frond"
        source.write_text(
            'import std.io.Console.{println}\n'
            'fun main(): void { println("embedded runtime ABI smoke") }\n',
            encoding="utf-8",
        )
        run([compiler, "native", "--target", target, source], cwd=work, env=isolated_env)
        output = work / ("Main.exe" if os.name == "nt" else "Main")
        if not output.is_file() or output.stat().st_size == 0:
            raise SystemExit(f"standalone compiler did not link {output}")
        result = subprocess.run([output], cwd=work, env=isolated_env,
                                capture_output=True, check=True)
        if result.stdout != b"embedded runtime ABI smoke\n" or result.stderr:
            raise SystemExit(
                f"standalone runtime ABI smoke output mismatch: {result.stdout!r} {result.stderr!r}"
            )
        print(f"standalone smoke test passed for {target}", flush=True)


def verify_self_hosting(package: Path, *, target: str, source_root: Path, env: dict[str, str]) -> None:
    """Require the packaged compiler to reach its own object-file fixed point."""
    executable_name = "fronc.exe" if os.name == "nt" else "fronc"
    output_name = "Main.exe" if os.name == "nt" else "Main"
    compiler = package / "bin" / executable_name
    source = source_root / "frondc" / "src" / "Main.frond"
    std = package / "std"
    toolchain = package / "assets" / "toolchain"
    if not source.is_file():
        raise SystemExit(f"missing compiler source: {source}")

    # Generation 1 must use the package-relative resources with no lookup
    # variables. Later generations keep their name Main, so provide the same
    # packaged paths explicitly to those generated executables.
    first_env = without_frond_overrides(env)
    first_env.pop("SDKROOT", None)
    next_env = dict(first_env)
    next_env["FRONDC_TOOLCHAIN"] = str(toolchain)
    next_env["FRONDC_STD_ROOT"] = str(std)

    with tempfile.TemporaryDirectory(prefix="frond-native-release-selfhost-") as raw:
        work = Path(raw)
        previous = compiler
        object_hashes: list[str] = []
        for generation in range(1, 4):
            generation_dir = work / f"generation-{generation}"
            generation_dir.mkdir()
            generation_env = first_env if generation == 1 else next_env
            command: list[os.PathLike[str] | str] = [
                previous,
                "native",
                "--target",
                target,
                "--std",
                std,
                source,
            ]
            run(command, cwd=generation_dir, env=generation_env)
            generated = generation_dir / output_name
            obj = generation_dir / "Main.o"
            if not generated.is_file() or generated.stat().st_size == 0:
                raise SystemExit(f"generation {generation} did not produce {output_name}")
            if not obj.is_file() or obj.stat().st_size == 0:
                raise SystemExit(f"generation {generation} did not produce Main.o")
            if os.name == "nt":
                verify_windows_machine(generated, obj)
            object_hashes.append(hashlib.sha256(obj.read_bytes()).hexdigest())
            print(f"generation {generation} Main.o SHA-256 {object_hashes[-1]}", flush=True)
            previous = generated

        if object_hashes[1] != object_hashes[2]:
            raise SystemExit("self-hosting fixed point failed: generations 2 and 3 differ")

        report = subprocess.run(
            [previous, "check", "--std", std, source],
            cwd=work,
            env=next_env,
            check=True,
            stdout=subprocess.PIPE,
        ).stdout
        if b"! errors 0" not in report:
            raise SystemExit("generation 3 did not check the compiler source with zero errors")
        print("generation 3 checked the compiler source: 0 errors", flush=True)
        shutil.copy2(previous, compiler)
        print("promoted generation 3 to the packaged compiler", flush=True)
        print(f"self-hosting fixed point passed for {target}", flush=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    bootstrap = parser.add_mutually_exclusive_group(required=True)
    bootstrap.add_argument(
        "--host", type=Path,
        help="Rust host used to create the initial bootstrap seed",
    )
    bootstrap.add_argument(
        "--seed-fronc", type=Path,
        help="existing native fronc used to bootstrap without the Rust host",
    )
    parser.add_argument("--toolchain", type=Path, required=True, help="prepared LLVM/lld release directory")
    parser.add_argument("--llvm-source-root", type=Path, required=True, help="checked-out LLVM slim-21.1.8 source")
    parser.add_argument("--target", required=True, help="native target triple used by fronc")
    parser.add_argument("--output", type=Path, required=True, help="empty staging directory")
    parser.add_argument("--version", default=os.environ.get("GITHUB_REF_NAME", "development"))
    parser.add_argument(
        "--source-root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
        help="Frond checkout containing frondc/ and std/",
    )
    args = parser.parse_args()

    source_root = args.source_root.resolve()
    host = args.host.resolve(strict=True) if args.host is not None else None
    seed_fronc = args.seed_fronc.resolve(strict=True) if args.seed_fronc is not None else None
    toolchain = args.toolchain.resolve(strict=True)
    llvm_source = args.llvm_source_root.resolve(strict=True)
    std = source_root / "std"
    builtin = source_root / "frondc" / "src" / "builtin"
    runtime_abi = source_root / "frondc" / "src" / "runtime" / "abi"
    entry = source_root / "frondc" / "src" / "Main.frond"
    frondc = source_root / "frondc"
    for path in (std, builtin, runtime_abi, entry):
        if not path.exists():
            raise SystemExit(f"missing Frond source input: {path}")

    output = prepare_output(args.output, source_root)

    build_env = without_frond_overrides(dict(os.environ))
    build_env["FRONDC_TOOLCHAIN"] = str(toolchain)
    build_env.pop("FRONDC_STD_ROOT", None)

    with tempfile.TemporaryDirectory(prefix="frond-native-release-bootstrap-") as raw:
        work = Path(raw)
        bootstrap_std = stage_bootstrap_sources(source_root, work / "bootstrap")
        native_work = work / "native"
        native_work.mkdir()
        if host is not None:
            seed = work / "frondc.fndo"
            run([host, "build", "-O", "2", "-o", seed], cwd=frondc, env=build_env)
            run(
                [host, "run", seed, "--", "native", "--target", args.target,
                 "--std", bootstrap_std, entry],
                cwd=native_work,
                env=build_env,
            )
        else:
            assert seed_fronc is not None
            run(
                [seed_fronc, "native", "--target", args.target, "--std", bootstrap_std, entry],
                cwd=native_work,
                env=build_env,
            )
        generated = native_work / ("Main.exe" if os.name == "nt" else "Main")
        if not generated.is_file() or generated.stat().st_size == 0:
            raise SystemExit(f"bootstrap did not produce the native compiler: {generated}")
        shutil.copy2(generated, output / "bin" / generated.name.replace("Main", "fronc", 1))

    copy_tree(std, output / "std")
    # Source checkouts can retain an empty directory after moving the tracked
    # files. Enforce the package layout even when copytree preserves it.
    shutil.rmtree(output / "std" / "builtin", ignore_errors=True)
    stage_runtime_toolchain(toolchain, output / "assets" / "toolchain")
    stage_llvm_licenses(llvm_source, output)
    # stage_runtime_toolchain may have supplied the compiler-builtins archive
    # and its rust-src license when the source link view omitted them. Publish
    # licenses from the staged package view so every shipped archive is covered.
    stage_link_view_licenses(output / "assets" / "toolchain", output)
    frond_license = source_root / "LICENSE"
    if not frond_license.is_file() or frond_license.stat().st_size == 0:
        raise SystemExit(f"missing Frond source license: {frond_license}")
    shutil.copy2(frond_license, output / "LICENSE")
    (output / "VERSION").write_text(
        f"frond native compiler {args.version}\ntarget: {args.target}\n"
        "bootstrap host: excluded from this distribution\n",
        encoding="utf-8",
    )
    (output / "README.md").write_text(
        "# Frond native compiler\n\n"
        "This package contains the self-hosted `fronc` compiler with language builtin "
        "and runtime ABI declarations embedded in the binary, the Frond standard library, and the LLVM/lld link view it needs for native "
        "programs. It does not require Rust at runtime. Linux requires glibc "
        "2.28 or newer and a system C++ runtime providing GLIBCXX_3.4.22. "
        "macOS 11 or newer uses the system libSystem. Windows 10 22H2 or newer "
        "is required. Windows packages include native link-view files. Frond and its standard library are licensed under MIT "
        "in `LICENSE`. Third-party licenses for LLVM/lld and any separately "
        "sourced link-view assets are in `licenses/`. Hashes for all other package files are in "
        "`MANIFEST.sha256`.\n\n"
        "Add `bin` to PATH and run `fronc native path/to/Main.frond`. The "
        "compiler finds `std/` and `assets/toolchain/` beside its executable. "
        "Use `--std` or `FRONDC_STD_ROOT` to select another standard library, "
        "and `FRONDC_TOOLCHAIN` to select another LLVM toolchain.\n",
        encoding="utf-8",
    )
    verify_self_hosting(output, target=args.target, source_root=source_root, env=build_env)
    smoke_test(output, target=args.target, env=build_env)
    write_manifest(output)
    (output / ".frond-native-release-staging").unlink()
    print(f"native distribution ready: {output}", flush=True)


if __name__ == "__main__":
    main()
