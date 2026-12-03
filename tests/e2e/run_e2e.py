"""Unified ComfyView opaque-box E2E test runner (100% Python 3.12 stdlib).

Usage:
  python -X utf8 tests/e2e/run_e2e.py --probe-only
  python -X utf8 tests/e2e/run_e2e.py --tier 1 --area FA1,FA2 -v
  python -X utf8 tests/e2e/run_e2e.py --tier all --json-report report.json
"""

from __future__ import annotations

import argparse
from collections import Counter
import ctypes
import json
import os
import subprocess
import sys
import time
import traceback
import unittest
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
REPO_ROOT = E2E_DIR.parents[1]

# Force deterministic UTF-8 and non-conflicting absolute CARGO_TARGET_DIR early.
os.environ["PYTHONUTF8"] = "1"
os.environ["PYTHONIOENCODING"] = "utf-8"
_CALLER_HAD_TARGET_OVERRIDE = bool(
    os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip()
)
if not _CALLER_HAD_TARGET_OVERRIDE:
    os.environ["CARGO_TARGET_DIR"] = str((REPO_ROOT / "target_test_e2e").resolve())
else:
    os.environ["CARGO_TARGET_DIR"] = str(
        Path(os.environ["COMFYVIEW_E2E_CARGO_TARGET_DIR"]).resolve()
    )
if not os.environ.get("SCCACHE_SERVER_PORT", "").strip():
    os.environ["SCCACHE_SERVER_PORT"] = "4231"
if (
    "COMFYVIEW_E2E_POST_M24" not in os.environ
    and (REPO_ROOT / "apps" / "comfyview-gpui" / "Cargo.toml").is_file()
    and not (REPO_ROOT / "src-tauri").exists()
):
    os.environ["COMFYVIEW_E2E_POST_M24"] = "1"

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
if hasattr(sys.stderr, "reconfigure"):
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.lib.targets import (  # noqa: E402
    TargetConfigError,
    TargetNotReadyError,
    TargetRegistry,
)
from tests.e2e.lib.workspace import (  # noqa: E402
    VALID_AREAS,
    get_test_metadata,
    rmtree_with_retry,
)


@dataclass
class TestRecord:
    id: str
    tier: int | None
    area: list[str]
    status: str  # PASS | FAIL | ERROR | SKIP | XFAIL
    duration_ms: float
    detail: str = ""


class E2ETestResult(unittest.TestResult):
    """Custom unittest.TestResult capturing tier, area, status, and duration_ms."""

    def __init__(self, *, strict: bool = True, verbosity: int = 1) -> None:
        super().__init__()
        self.strict = strict
        self.verbosity = verbosity
        self.records: list[TestRecord] = []
        self._start_times: dict[int, float] = {}
        self._printed_outcome: set[int] = set()
        self._newline: bool = True

    def startTest(self, test: unittest.TestCase) -> None:
        super().startTest(test)
        self._start_times[id(test)] = time.perf_counter()
        if self.verbosity >= 2:
            if not self._newline:
                print(flush=True)
            tier, areas, tid = get_test_metadata(test)
            tag = f"[T{tier or '?'} {'/'.join(areas) if areas else 'HARNESS'}]"
            print(f"{tag} {tid} ... ", end="", flush=True)
            self._newline = False

    def stopTest(self, test: unittest.TestCase) -> None:
        key = id(test)
        if self.verbosity >= 2 and not self._newline:
            print(flush=True)
            self._newline = True
        self._start_times.pop(key, None)
        self._printed_outcome.discard(key)
        super().stopTest(test)

    def _record(
        self,
        test: unittest.TestCase,
        status: str,
        detail: str = "",
        *,
        timing_test: unittest.TestCase | None = None,
    ) -> None:
        timing_obj = timing_test if timing_test is not None else test
        t0 = self._start_times.get(id(timing_obj))
        dur_ms = round((time.perf_counter() - t0) * 1000.0, 2) if t0 is not None else 0.0
        tier, areas, tid = get_test_metadata(test)
        self.records.append(
            TestRecord(
                id=tid,
                tier=tier,
                area=list(areas),
                status=status,
                duration_ms=dur_ms,
                detail=detail,
            )
        )
        key = id(test)
        if self.verbosity >= 2:
            tag = f"[T{tier or '?'} {'/'.join(areas) if areas else 'HARNESS'}]"
            is_subtest = timing_test is not None and timing_test is not test
            if (
                not is_subtest
                and not self._newline
                and key in self._start_times
                and key not in self._printed_outcome
            ):
                print(f"{status} ({dur_ms:.1f}ms)", flush=True)
                self._printed_outcome.add(key)
                self._newline = True
            else:
                if not self._newline:
                    print(flush=True)
                indent = "  " if is_subtest else ""
                print(f"{indent}{tag} {tid} ... {status} ({dur_ms:.1f}ms)", flush=True)
                self._printed_outcome.add(key)
                self._newline = True
        elif self.verbosity == 1:
            ch = {
                "PASS": ".",
                "FAIL": "F",
                "ERROR": "E",
                "SKIP": "S",
                "XFAIL": "x",
            }.get(status, "?")
            print(ch, end="", flush=True)

    def addSuccess(self, test: unittest.TestCase) -> None:
        super().addSuccess(test)
        self._record(test, "PASS")

    def addFailure(self, test: unittest.TestCase, err: Any) -> None:
        super().addFailure(test, err)
        msg = "".join(traceback.format_exception(*err))
        self._record(test, "FAIL", msg)

    def addError(self, test: unittest.TestCase, err: Any) -> None:
        exc_val = err[1]
        if isinstance(exc_val, TargetNotReadyError):
            super().addFailure(test, err)
            msg = "".join(traceback.format_exception(*err))
            self._record(test, "FAIL", msg)
            return
        super().addError(test, err)
        msg = "".join(traceback.format_exception(*err))
        self._record(test, "ERROR", msg)

    def addSkip(self, test: unittest.TestCase, reason: str) -> None:
        parent = getattr(test, "test_case", None)
        timing_test = parent if isinstance(parent, unittest.TestCase) else None
        if self.strict:
            try:
                raise AssertionError(
                    f"Silent skips are forbidden in --strict mode: {reason}"
                )
            except AssertionError:
                err = sys.exc_info()
                super().addFailure(test, err)
                self._record(
                    test,
                    "FAIL",
                    f"Strict mode rejected skip: {reason}",
                    timing_test=timing_test,
                )
                return
        super().addSkip(test, reason)
        self._record(test, "SKIP", reason, timing_test=timing_test)

    def addSubTest(
        self,
        test: unittest.TestCase,
        subtest: unittest.TestCase,
        err: Any,
    ) -> None:
        if err is None:
            super().addSubTest(test, subtest, None)
            return
        is_target_not_ready = isinstance(err[1], TargetNotReadyError)
        failure_exc = getattr(test, "failureException", AssertionError) or AssertionError
        is_failure = is_target_not_ready or issubclass(err[0], failure_exc)
        if is_target_not_ready and not issubclass(err[0], failure_exc):
            if getattr(self, "failfast", False):
                self.stop()
            self.failures.append((subtest, self._exc_info_to_string(err, test)))
            self._mirrorOutput = True
        else:
            super().addSubTest(test, subtest, err)
        status = "FAIL" if is_failure else "ERROR"
        msg = "".join(traceback.format_exception(*err))
        self._record(subtest, status, msg, timing_test=test)

    def addExpectedFailure(self, test: unittest.TestCase, err: Any) -> None:
        orig_tb = "".join(traceback.format_exception(*err))
        if self.strict:
            try:
                raise AssertionError(
                    "Expected failures (@unittest.expectedFailure) are forbidden in --strict mode"
                ) from err[1]
            except AssertionError:
                strict_err = sys.exc_info()
                super().addFailure(test, strict_err)
                self._record(
                    test,
                    "FAIL",
                    f"Strict mode rejected @unittest.expectedFailure:\n{orig_tb}",
                )
                return
        super().addExpectedFailure(test, err)
        self._record(test, "XFAIL", orig_tb)

    def addUnexpectedSuccess(self, test: unittest.TestCase) -> None:
        super().addUnexpectedSuccess(test)
        self._record(
            test,
            "FAIL",
            "Unexpected success (XPASS): test decorated with @unittest.expectedFailure passed unexpectedly",
        )


def _iter_tests(suite: unittest.TestSuite) -> list[unittest.TestCase]:
    out: list[unittest.TestCase] = []
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            out.extend(_iter_tests(item))
        else:
            out.append(item)
    return out


def _parse_areas(raw_areas: list[str] | None) -> set[str]:
    if not raw_areas:
        return set()
    chosen: set[str] = set()
    for item in raw_areas:
        for tok in item.split(","):
            norm = tok.strip().upper()
            if not norm:
                continue
            if norm not in VALID_AREAS:
                raise ValueError(f"Unknown feature area {norm!r}; expected FA1..FA9")
            chosen.add(norm)
    return chosen


def _discover_tier_suite(
    tiers: list[int],
    area_filter: set[str],
) -> unittest.TestSuite:
    loader = unittest.TestLoader()
    filtered = unittest.TestSuite()
    failed_test_cls = getattr(unittest.loader, "_FailedTest", None)
    for tier in tiers:
        tier_dir = E2E_DIR / f"tier{tier}"
        if not tier_dir.is_dir():
            continue
        discovered = loader.discover(
            start_dir=str(tier_dir),
            pattern="test_*.py",
            top_level_dir=str(REPO_ROOT),
        )
        for tc in _iter_tests(discovered):
            if (
                (failed_test_cls is not None and isinstance(tc, failed_test_cls))
                or type(tc).__name__ == "_FailedTest"
            ):
                filtered.addTest(tc)
                continue
            t_tier, t_areas, _ = get_test_metadata(tc)
            effective_tier = t_tier if t_tier is not None else tier
            if effective_tier not in tiers:
                continue
            if area_filter and not (set(t_areas) & area_filter):
                continue
            filtered.addTest(tc)
    return filtered


def _discover_self_tests() -> unittest.TestSuite:
    loader = unittest.TestLoader()
    return loader.discover(
        start_dir=str(E2E_DIR),
        pattern="test_harness_self.py",
        top_level_dir=str(REPO_ROOT),
    )


def _run_suite(
    suite: unittest.TestSuite,
    *,
    strict: bool,
    failfast: bool,
    verbosity: int,
) -> E2ETestResult:
    result = E2ETestResult(strict=strict, verbosity=verbosity)
    result.failfast = failfast
    result.startTestRun()
    try:
        suite.run(result)
    finally:
        result.stopTestRun()
    if verbosity == 1 and result.records:
        print()
    elif verbosity >= 2 and not result._newline:
        print(flush=True)
        result._newline = True
    return result


def _probe_host_session() -> dict[str, Any]:
    """Detect Windows desktop session lock / clipboard access before live GUI tests."""
    if os.name != "nt":
        return {
            "platform": sys.platform,
            "session_locked": False,
            "clipboard_accessible": True,
            "warning": None,
        }

    session_locked = False
    try:
        proc = subprocess.run(
            ["tasklist", "/FI", "IMAGENAME eq LogonUI.exe", "/NH"],
            capture_output=True,
            text=True,
            timeout=3,
            check=False,
        )
        session_locked = "logonui.exe" in (proc.stdout or "").lower()
    except Exception:
        session_locked = False

    clipboard_accessible = False
    try:
        user32 = ctypes.windll.user32
        if user32.OpenClipboard(0):
            clipboard_accessible = True
            user32.CloseClipboard()
    except Exception:
        clipboard_accessible = False

    warning: str | None = None
    if session_locked or not clipboard_accessible:
        warning = (
            "Windows desktop session is locked or Win32 clipboard is inaccessible; "
            "--poc-verify and clipboard E2E tests (t3_08, t4_06, t4_07) require an unlocked desktop session."
        )
    return {
        "platform": sys.platform,
        "session_locked": session_locked,
        "clipboard_accessible": clipboard_accessible,
        "warning": warning,
    }


def _print_probe_summary(probe_dict: dict[str, Any]) -> None:
    counts = probe_dict["counts"]
    print("\n=== ComfyView E2E Target Probe ===")
    print(f"Repo root       : {probe_dict['repo_root']}")
    print(f"CARGO_TARGET_DIR: {probe_dict['cargo_target_dir']}")
    host_session = probe_dict.get("host_session")
    if isinstance(host_session, dict):
        lock_state = "LOCKED" if host_session.get("session_locked") else "unlocked"
        clip_state = "ok" if host_session.get("clipboard_accessible") else "inaccessible"
        print(f"Host session    : {lock_state} (clipboard={clip_state})")
        if host_session.get("warning"):
            print(f"[WARN] {host_session['warning']}")
    print(
        f"Targets         : {counts['ready']} ready, "
        f"{counts['awaiting_build']} awaiting_build, "
        f"{counts['missing_toolchain']} missing_toolchain, "
        f"{counts['archived']} archived"
    )
    for name, info in probe_dict["targets"].items():
        status = info["status"]
        marker = "READY" if status == "ready" else status.upper()
        loc = info["path"] or info["detail"]
        print(f"  - {name:16s} [{marker:17s}] {loc}")
    print("\nPer-Feature-Area Readiness:")
    for fa, buckets in probe_dict["per_area"].items():
        r_list = ", ".join(buckets["ready"]) or "-"
        a_list = ", ".join(buckets["awaiting"]) or "-"
        print(f"  {fa}: ready=[{r_list}] | awaiting=[{a_list}]")


def _print_failures(result: E2ETestResult) -> None:
    failed = [r for r in result.records if r.status in ("FAIL", "ERROR")]
    if failed:
        print("\n=== Failures / Errors ===")
        for rec in failed:
            print(f"\n--- {rec.status}: {rec.id} ({rec.duration_ms:.1f}ms) ---")
            print(rec.detail.rstrip())

    xfails = [r for r in result.records if r.status == "XFAIL"]
    if xfails:
        print("\n=== Expected Failures (XFAIL) ===")
        for rec in xfails:
            print(f"\n--- XFAIL: {rec.id} ({rec.duration_ms:.1f}ms) ---")
            if rec.detail:
                print(rec.detail.rstrip())

    recorded_counts = Counter(r.id for r in failed)
    unrecorded: list[tuple[str, str, str]] = []

    def _entry_id(obj: Any) -> str:
        try:
            return get_test_metadata(obj)[2]
        except Exception:
            return repr(obj)

    for label, entries in (("FAILURE", result.failures), ("ERROR", result.errors)):
        for test_obj, tb_str in entries:
            tid = _entry_id(test_obj)
            if recorded_counts[tid] > 0:
                recorded_counts[tid] -= 1
            else:
                unrecorded.append((label, tid, str(tb_str)))

    for test_obj in result.unexpectedSuccesses:
        tid = _entry_id(test_obj)
        if recorded_counts[tid] > 0:
            recorded_counts[tid] -= 1
        else:
            unrecorded.append(
                (
                    "UNEXPECTED_SUCCESS",
                    tid,
                    "Test marked @unittest.expectedFailure passed unexpectedly",
                )
            )

    if result.strict:
        for test_obj, tb_str in result.expectedFailures:
            tid = _entry_id(test_obj)
            if recorded_counts[tid] > 0:
                recorded_counts[tid] -= 1
            else:
                unrecorded.append(("EXPECTED_FAILURE_STRICT", tid, str(tb_str)))

    if unrecorded:
        print("\n=== Unrecorded Failures / Errors ===")
        for label, tid, tb_str in unrecorded:
            print(f"\n--- {label}: {tid} ---")
            if tb_str:
                print(tb_str.rstrip())


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="ComfyView Opaque-Box E2E Test Runner (Python 3.12 stdlib)"
    )
    parser.add_argument(
        "--tier",
        choices=("1", "2", "3", "4", "all"),
        default="all",
        help="Test tier to execute (default: all)",
    )
    parser.add_argument(
        "--area",
        action="append",
        default=[],
        help="Filter by feature area FA1..FA9 (repeatable or comma-separated)",
    )
    parser.add_argument(
        "--probe-only",
        action="store_true",
        help="Run harness self-tests and probe target availability without faking passes",
    )
    parser.add_argument(
        "--strict",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Fail on unready targets or skipped tests (default: True)",
    )
    parser.add_argument(
        "--json-report",
        type=Path,
        default=None,
        help="Write structured JSON test report to path",
    )
    parser.add_argument(
        "--failfast",
        action="store_true",
        help="Stop on first failure or error",
    )
    parser.add_argument(
        "--keep-target",
        action="store_true",
        help="Keep ephemeral target_test_e2e/ directory after run (also COMFYVIEW_E2E_KEEP_TARGET=1)",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="count",
        default=0,
        help="Increase output verbosity (-v for per-test status)",
    )
    return parser


def _cleanup_ephemeral_target_dir(*, keep_target: bool) -> None:
    if keep_target or _CALLER_HAD_TARGET_OVERRIDE:
        return
    if os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip():
        return
    if os.environ.get("COMFYVIEW_E2E_KEEP_TARGET", "").strip().lower() in (
        "1",
        "true",
        "yes",
    ):
        return
    ephemeral_dir = (REPO_ROOT / "target_test_e2e").resolve()
    if ephemeral_dir.exists():
        rmtree_with_retry(ephemeral_dir)
        if not ephemeral_dir.exists():
            print(f"[e2e] Cleaned ephemeral target dir: {ephemeral_dir}")


def _main_inner(args: argparse.Namespace) -> int:
    verbosity = 2 if args.verbose >= 1 else 1

    try:
        area_filter = _parse_areas(args.area)
    except ValueError as exc:
        print(f"Argument error: {exc}", file=sys.stderr)
        return 2

    try:
        registry = TargetRegistry()
        probe_report = registry.probe_all(refresh=True)
    except TargetConfigError as exc:
        print(f"Target configuration error: {exc}", file=sys.stderr)
        return 2

    probe_dict = probe_report.to_dict()
    probe_dict["host_session"] = _probe_host_session()

    if args.probe_only:
        self_suite = _discover_self_tests()
        result = _run_suite(
            self_suite,
            strict=True,
            failfast=args.failfast,
            verbosity=verbosity,
        )
        _print_failures(result)
        _print_probe_summary(probe_dict)

        passed = sum(1 for r in result.records if r.status == "PASS")
        failed = sum(1 for r in result.records if r.status in ("FAIL", "ERROR"))
        skipped = sum(1 for r in result.records if r.status == "SKIP")
        xfail = sum(1 for r in result.records if r.status == "XFAIL")
        xpass = len(result.unexpectedSuccesses)
        total = len(result.records)
        was_successful = result.wasSuccessful()
        summary_parts = [f"{passed} passed", f"{failed} failed", f"{skipped} skipped"]
        if xfail:
            summary_parts.append(f"{xfail} xfail")
        if xpass:
            summary_parts.append(f"{xpass} unexpected_successes")
        print(
            f"\nHarness Self-Tests: {', '.join(summary_parts)} "
            f"(total={total})"
        )
        ok = (
            total > 0
            and result.testsRun > 0
            and failed == 0
            and skipped == 0
            and xfail == 0
            and was_successful
            and not result.failures
            and not result.errors
            and not result.skipped
            and not result.expectedFailures
            and not result.unexpectedSuccesses
            and probe_report.core_toolchains_ready
        )
        payload = {
            "mode": "probe-only",
            "ok": ok,
            "self_tests": {
                "total": total,
                "passed": passed,
                "failed": failed,
                "skipped": skipped,
                "xfail": xfail,
                "expected_failures": len(result.expectedFailures),
                "unexpected_successes": xpass,
                "was_successful": was_successful,
                "records": [asdict(r) for r in result.records],
            },
            "probe": probe_dict,
        }
        if args.json_report is not None:
            args.json_report.parent.mkdir(parents=True, exist_ok=True)
            args.json_report.write_text(
                json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8"
            )
        return 0 if ok else 1

    tiers = [1, 2, 3, 4] if args.tier == "all" else [int(args.tier)]
    suite = _discover_tier_suite(tiers, area_filter)
    result = _run_suite(
        suite,
        strict=args.strict,
        failfast=args.failfast,
        verbosity=verbosity,
    )
    _print_failures(result)

    passed = sum(1 for r in result.records if r.status == "PASS")
    failed = sum(1 for r in result.records if r.status in ("FAIL", "ERROR"))
    skipped = sum(1 for r in result.records if r.status == "SKIP")
    xfail = sum(1 for r in result.records if r.status == "XFAIL")
    xpass = len(result.unexpectedSuccesses)
    total = len(result.records)
    was_successful = result.wasSuccessful()

    summary_parts = [f"{passed} passed", f"{failed} failed", f"{skipped} skipped"]
    if xfail:
        summary_parts.append(f"{xfail} xfail")
    if xpass:
        summary_parts.append(f"{xpass} unexpected_successes")
    print(
        f"\nE2E Summary (tiers={tiers}, areas={sorted(area_filter) or 'ALL'}, strict={args.strict}): "
        f"{', '.join(summary_parts)} (total={total})"
    )

    ok = (
        total > 0
        and failed == 0
        and was_successful
        and not result.failures
        and not result.errors
        and not result.unexpectedSuccesses
        and (
            not args.strict
            or (
                skipped == 0
                and xfail == 0
                and not result.skipped
                and not result.expectedFailures
            )
        )
    )
    if total == 0:
        print("ERROR: Zero E2E tests discovered for selection.", file=sys.stderr)

    if args.json_report is not None:
        args.json_report.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "mode": "e2e",
            "ok": ok,
            "tiers": tiers,
            "areas": sorted(area_filter),
            "strict": args.strict,
            "was_successful": was_successful,
            "counts": {
                "total": total,
                "passed": passed,
                "failed": failed,
                "skipped": skipped,
                "xfail": xfail,
                "expected_failures": len(result.expectedFailures),
                "unexpected_successes": xpass,
            },
            "records": [asdict(r) for r in result.records],
            "probe": probe_dict,
        }
        args.json_report.write_text(
            json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8"
        )

    return 0 if ok else 1


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    try:
        return _main_inner(args)
    finally:
        _cleanup_ephemeral_target_dir(keep_target=args.keep_target)


if __name__ == "__main__":
    raise SystemExit(main())
