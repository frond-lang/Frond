"""Verify a native compiler archive, its link view and its clean-room smoke."""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import subprocess
import tarfile
import tempfile
import zipfile


def verify_checksum(archive: Path, checksum: Path) -> None:
    parts = checksum.read_text(encoding="ascii").strip().split(maxsplit=1)
    if len(parts) != 2 or parts[1].removeprefix("*") != archive.name:
        raise SystemExit(f"checksum does not name {archive.name}")
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest != parts[0].lower():
        raise SystemExit(f"archive checksum mismatch: {archive.name}")
    print(f"{archive.name} SHA-256 {digest}", flush=True)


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
        if path.is_file() and path != manifest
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
        return ("libSystem.tbd", "libcompiler_builtins.a")
    if target.endswith("-w64-windows-gnu"):
        files = (
            "crt2.o", "libmingw32.a", "libmingwex.a", "libgcc.a",
            "libmsvcrt.a", "libkernel32.a", "libws2_32.a",
        )
        return files + (("libcompiler_builtins.a",) if target.startswith("aarch64-") else ())
    raise SystemExit(f"unsupported release target: {target}")


def check_image(path: Path, target: str) -> None:
    """Check the deployment metadata of the actual package and smoke binaries."""
    if target.endswith("-unknown-linux-gnu"):
        with path.open("rb") as image:
            header = image.read(20)
        machine = int.from_bytes(header[18:20], "little")
        expected = 183 if target.startswith("aarch64-") else 62
        if header[:6] != b"\x7fELF\x02\x01" or machine != expected:
            raise SystemExit(f"wrong Linux ELF architecture for {path.name}: {machine}")
        info = subprocess.check_output(
            ["readelf", "--version-info", "--wide", path],
            env={**os.environ, "LC_ALL": "C"}, text=True,
        )
        limits = {"GLIBC": (2, 28), "GLIBCXX": (3, 4, 22), "CXXABI": (1, 3, 11)}
        required = {}
        for name, version in re.findall(r"Name: (GLIBC|GLIBCXX|CXXABI)_([0-9.]+)", info):
            parts = tuple(map(int, version.split(".")))
            if parts > limits[name]:
                raise SystemExit(f"{path.name} exceeds the supported Linux baseline: {name}_{version}")
            required[name] = max(parts, required.get(name, ()))
        if "GLIBC" not in required:
            raise SystemExit(f"missing glibc version information in {path.name}")
        versions = ", ".join(f"{name}_{'.'.join(map(str, v))}" for name, v in sorted(required.items()))
        summary = f"ELF machine {machine}, {versions}"
    elif target.endswith("-apple-darwin"):
        info = subprocess.check_output(["otool", "-l", path], text=True)
        versions = re.findall(r"^\s*minos\s+([0-9.]+)\s*$", info, re.MULTILINE)
        if not versions or any(tuple(map(int, v.split("."))) > (11, 0, 0) for v in versions):
            raise SystemExit(f"missing or unsupported macOS deployment target in {path.name}: {versions}")
        arch = "arm64" if target.startswith("aarch64-") else "x86_64"
        subprocess.run(["lipo", path, "-verify_arch", arch], check=True)
        summary = f"macOS {arch} minos {', '.join(versions)}"
    else:
        # An x64 executable can run under emulation on Windows ARM64.
        with path.open("rb") as image:
            image.seek(0x3C)
            image.seek(int.from_bytes(image.read(4), "little"))
            signature = image.read(4)
            machine = int.from_bytes(image.read(2), "little")
        expected = 0xAA64 if target.startswith("aarch64-") else 0x8664
        if signature != b"PE\0\0" or machine != expected:
            raise SystemExit(f"wrong Windows architecture for {path.name}: {machine:#06x}")
        summary = f"PE machine {machine:#06x}"
    print(f"verified {path.name}: {summary}", flush=True)


def verify_package(package: Path, target: str, *, source_root: Path) -> None:
    version = (package / "VERSION").read_text(encoding="utf8").splitlines()
    if f"target: {target}" not in version:
        raise SystemExit(f"package VERSION does not identify target {target}")
    for relative in (
        "LICENSE", "README.md", "licenses/LLVM-PROJECT-LICENSE.TXT",
        "assets/toolchain/VERSION",
    ):
        path = package / relative
        if not path.is_file() or path.stat().st_size == 0:
            raise SystemExit(f"native compiler package is missing {relative}")
    for relative in ("bin", "std", "assets/toolchain/linkview"):
        if not (package / relative).is_dir():
            raise SystemExit(f"native compiler package is missing directory {relative}")
    for relative in ("std/builtin", "std/runtime", "frondc/src/runtime/abi"):
        if (package / relative).exists():
            raise SystemExit(f"native compiler package still contains {relative}")
    if any(package.rglob("*.fndo")):
        raise SystemExit("native compiler package contains a bootstrap artifact")
    view = package / "assets/toolchain/linkview"
    for name in required_link_view(target):
        asset = view / name
        if not asset.is_file() or asset.stat().st_size == 0:
            raise SystemExit(f"package link view is missing {asset.relative_to(package)}")
    licenses = [
        ("libSystem.tbd", "ZIG-MIT-LICENSE.txt", "ZIG-MIT-LICENSE.txt"),
        ("libcompiler_builtins.a", "COMPILER-BUILTINS-LICENSE.txt", "RUST-COMPILER-BUILTINS-LICENSE.txt"),
    ]
    if target == "aarch64-w64-windows-gnu":
        licenses.append(("crt2.o", "LLVM-MINGW-LICENSE.txt", "LLVM-MINGW-LICENSE.txt"))
    for asset, original, published in licenses:
        if (view / asset).is_file():
            license_file = package / "licenses" / published
            if not (view / original).is_file() or not license_file.is_file() or (
                not license_file.stat().st_size or license_file.read_bytes() != (view / original).read_bytes()
            ):
                raise SystemExit(f"{asset} is missing its matching {published}")

    compiler = package / "bin" / ("fronc.exe" if os.name == "nt" else "fronc")
    toolchain = package / "assets/toolchain"
    lld = toolchain / "bin" / ("lld.exe" if os.name == "nt" else "lld")
    library = "llvm.dll" if os.name == "nt" else (
        "llvm.dylib" if target.endswith("-darwin") else "llvm.so"
    )
    for binary in (compiler, lld, toolchain / "lib" / library):
        check_image(binary, target)
    source_root.mkdir(parents=True)
    source = source_root / "Main.frond"
    source.write_text(
        "import std.io.Console.{println}\n"
        'fun main(): void { println("clean-room native package passed") }\n',
        encoding="utf8",
    )
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("FRONDC_") and key != "SDKROOT"}
    subprocess.run([compiler, "native", source], cwd=source_root, env=env, check=True, timeout=300)
    output = source_root / ("Main.exe" if os.name == "nt" else "Main")
    if not output.is_file() or output.stat().st_size == 0:
        raise SystemExit("clean-room archive smoke did not produce the program")
    check_image(output, target)
    result = subprocess.run([output], cwd=source_root, env=env, check=True,
                            capture_output=True, timeout=60)
    if result.stdout != b"clean-room native package passed\n" or result.stderr:
        raise SystemExit(f"clean-room archive smoke output mismatch: {result.stdout!r}, {result.stderr!r}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--target", required=True)
    parser.add_argument("--checksum", type=Path, help="verify the archive SHA-256 sidecar before extraction")
    parser.add_argument("--extract-to", type=Path, help="keep a verified native seed in a new directory")
    args = parser.parse_args()
    archive = args.archive.resolve(strict=True)
    if args.checksum is not None:
        verify_checksum(archive, args.checksum)
    elif args.extract_to is not None:
        parser.error("--extract-to requires --checksum")
    with tempfile.TemporaryDirectory(prefix="frond-native-archive-") as raw:
        temporary = Path(raw)
        if args.extract_to:
            try:
                args.extract_to.mkdir(parents=True, exist_ok=False)
            except FileExistsError:
                raise SystemExit(f"refusing to extract over existing seed directory: {args.extract_to}")
            package = args.extract_to.resolve(strict=True)
        else:
            package = temporary / "package"
            package.mkdir()
        extract_archive(archive, package)
        verify_manifest(package)
        # An ASCII filename under a multibyte path must still produce Main.
        verify_package(package, args.target, source_root=temporary / "工作区 🌱")
    print(f"native archive, checksum manifest, link view and clean-room smoke passed for {args.target}",
          flush=True)


if __name__ == "__main__":
    main()
