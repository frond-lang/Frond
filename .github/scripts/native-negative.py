"""Run negative compiler cases with the standalone native fronc package."""

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CASES = ROOT.parent / "tests" / "negative" / "cases"
EXPECT = re.compile(r"^// EXPECT: (.+?)\s*$", re.MULTILINE)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path, help="standalone native fronc executable")
    parser.add_argument("--std", type=Path, required=True, help="standard-library directory")
    parser.add_argument("--cases", type=Path, default=DEFAULT_CASES, help="negative case directory")
    parser.add_argument(
        "--allow-missing-diagnostic", action="store_true",
        help="record cases whose compiler reports failure without a diagnostic as unsupported",
    )
    args = parser.parse_args()

    compiler = args.compiler.resolve(strict=True)
    std = args.std.resolve(strict=True)
    cases_dir = args.cases.resolve(strict=True)
    cases = sorted(cases_dir.glob("*.frond"))
    if not cases:
        parser.error(f"no .frond cases found in {cases_dir}")

    env = {key: value for key, value in os.environ.items() if not key.startswith("FRONDC_")}
    passed = 0
    failed = 0
    with tempfile.TemporaryDirectory(prefix="frond-native-negative-") as raw:
        work = Path(raw)
        for case in cases:
            source = case.read_text(encoding="utf8")
            match = EXPECT.search(source)
            if match is None:
                print(f"FAIL: {case.stem} — missing // EXPECT: diagnostic marker")
                failed += 1
                continue

            case_work = work / case.stem
            case_work.mkdir()
            entry = case_work / "Main.frond"
            shutil.copyfile(case, entry)
            try:
                result = subprocess.run(
                    [str(compiler), "check", "--std", str(std), entry.name],
                    cwd=case_work,
                    env=env,
                    capture_output=True,
                    text=True,
                    encoding="utf8",
                    errors="replace",
                    timeout=60,
                )
            except (OSError, subprocess.TimeoutExpired) as error:
                print(f"FAIL: {case.stem} — {error}")
                failed += 1
                continue

            diagnostic = result.stdout + result.stderr
            expected = match.group(1)
            if result.returncode == 1 and expected in diagnostic:
                print(f"PASS: {case.stem}")
                passed += 1
            else:
                if result.returncode == 1 and not diagnostic.strip() and args.allow_missing_diagnostic:
                    print(f"UNSUPPORTED: {case.stem} — compiler exited 1 without a diagnostic")
                    continue
                print(
                    f"FAIL: {case.stem} — exit={result.returncode}, "
                    f"expected diagnostic containing {expected!r}"
                )
                detail = diagnostic.strip()
                if detail:
                    for line in detail.splitlines()[:4]:
                        print(f"    {line}")
                else:
                    print("    compiler produced no diagnostic output")
                failed += 1

    unsupported = len(cases) - passed - failed
    print(f"native negative tests: {passed} passed, {unsupported} unsupported, {failed} failed")
    return int(failed != 0)


if __name__ == "__main__":
    raise SystemExit(main())
