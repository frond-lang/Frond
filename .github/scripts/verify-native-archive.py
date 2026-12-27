"""Verify a native compiler archive, its link view and its clean-room smoke."""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import subprocess
import tarfile
import tempfile
import zipfile


def relative_member(name: str) -> Path:
    normalized = name.replace("\\", "/").rstrip("/")
    if normalized in {"", "."}:
        return Path()
    posix = PurePosixPath(normalized)
    windows = PureWindowsPath(normalized)
    if not normalized or posix.is_absolute() or windows.is_absolute() or windows.drive:
        raise SystemExit(f"unsafe archive member: {name!r}")
    if any(part in {"", ".", ".."} for part in posix.parts):
        raise SystemExit(f"unsafe archive member: {name!r}")
    return Path(*posix.parts)


def extract_archive(archive: Path, destination: Path) -> None:
    destination = destination.resolve(strict=True)
    if archive.name.endswith(".tar.gz"):
        with tarfile.open(archive, "r:gz") as bundle:
            for member in bundle.getmembers():
                relative_member(member.name)
            bundle.extractall(destination, filter="data")
        return
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as bundle:
            for member in bundle.infolist():
                relative_member(member.filename)
            bundle.extractall(destination)
        return
    raise SystemExit(f"unsupported native compiler archive: {archive}")


def verify_manifest(package: Path) -> None:
    manifest = package / "MANIFEST.sha256"
    expected: dict[str, str] = {}
    for line_number, line in enumerate(manifest.read_text(encoding="utf8").splitlines(), 1):
        parts = line.split(maxsplit=1)
        if len(parts) != 2 or len(parts[0]) != 64:
            raise SystemExit(f"invalid MANIFEST.sha256 line {line_number}")
        relative = relative_member(parts[1].lstrip("* ")).as_posix()
        if relative in expected:
            raise SystemExit(f"duplicate manifest path: {relative}")
        expected[relative] = parts[0].lower()

    actual = {
        path.relative_to(package).as_posix()
        for path in package.rglob("*")
        if path.is_file() and path.name != "MANIFEST.sha256"
    }
    if actual != expected.keys():
        raise SystemExit(
            f"manifest file set mismatch, missing={sorted(expected.keys() - actual)}, "
            f"unlisted={sorted(actual - expected.keys())}"
        )
    for relative, digest in expected.items():
        actual_digest = hashlib.sha256((package / relative).read_bytes()).hexdigest()
        if actual_digest != digest:
            raise SystemExit(f"manifest checksum mismatch: {relative}")


def required_link_view(target: str) -> tuple[str, ...]:
    if target.endswith("-unknown-linux-gnu"):
        return (
            "Scrt1.o", "crti.o", "crtn.o", "libc.so.6",
            "libc_nonshared.a", "libgcc.a", "libdl.so.2",
        )
    if target.endswith("-apple-darwin"):
        return ("libSystem.tbd",)
    if target.endswith("-w64-windows-gnu"):
        files = (
            "crt2.o", "libmingw32.a", "libmingwex.a", "libgcc.a",
            "libmsvcrt.a", "libkernel32.a", "libws2_32.a",
        )
        return files + (("libcompiler_builtins.a",) if target.startswith("aarch64-") else ())
    raise SystemExit(f"unsupported release target: {target}")


def verify_package(package: Path, target: str, *, source_root: Path) -> None:
    version = (package / "VERSION").read_text(encoding="utf8").splitlines()
    if f"target: {target}" not in version:
        raise SystemExit(f"package VERSION does not identify target {target}")
    for relative in (
        "LICENSE", "README.md", "licenses/LLVM-PROJECT-LICENSE.TXT", "bin", "std",
        "assets/toolchain/VERSION",
    ):
        if not (package / relative).exists():
            raise SystemExit(f"native compiler package is missing {relative}")
    if (package / "std/builtin").exists():
        raise SystemExit("native compiler package still contains std/builtin")
    view = package / "assets/toolchain/linkview"
    for name in required_link_view(target):
        asset = view / name
        if not asset.is_file() or asset.stat().st_size == 0:
            raise SystemExit(f"package link view is missing {asset.relative_to(package)}")
    if target.endswith("-apple-darwin") and not (package / "licenses/ZIG-MIT-LICENSE.txt").is_file():
        raise SystemExit("macOS link-interface package is missing the Zig MIT license")
    if (view / "libcompiler_builtins.a").is_file() and not (
        package / "licenses/RUST-COMPILER-BUILTINS-LICENSE.txt"
    ).is_file():
        raise SystemExit("package builtins archive is missing the Rust compiler-builtins license")

    compiler = package / "bin" / ("fronc.exe" if os.name == "nt" else "fronc")
    source_root.mkdir(parents=True)
    source = source_root / "Main.frond"
    source.write_text(
        "import std.io.Console.{println}\n"
        'fun main(): void { println("clean-room native package passed") }\n',
        encoding="utf8",
    )
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("FRONDC_") and key != "SDKROOT"}
    subprocess.run([compiler, "native", source], cwd=source_root, env=env, check=True,
                   capture_output=True, timeout=300)
    output = source_root / ("Main.exe" if os.name == "nt" else "Main")
    if not output.is_file() or output.stat().st_size == 0:
        raise SystemExit("clean-room archive smoke did not produce the program")
    result = subprocess.run([output], cwd=source_root, env=env, check=True,
                            capture_output=True, timeout=60)
    if result.stdout != b"clean-room native package passed\n" or result.stderr:
        raise SystemExit(f"clean-room archive smoke output mismatch: {result.stdout!r}, {result.stderr!r}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--target", required=True)
    args = parser.parse_args()
    archive = args.archive.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="frond-native-archive-") as raw:
        temporary = Path(raw)
        package = temporary / "package"
        package.mkdir()
        extract_archive(archive, package)
        verify_manifest(package)
        verify_package(package, args.target, source_root=temporary / "work")
    print(f"native archive, checksum manifest, link view and clean-room smoke passed for {args.target}",
          flush=True)


if __name__ == "__main__":
    main()
