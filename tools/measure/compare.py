#!/usr/bin/env python3
"""Compare two redacted reports produced by tools/measure/analyze.py."""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from typing import Any

REPORT_SCHEMA = "larp-measure-report@1"
COMPARE_SCHEMA = "larp-measure-compare@1"

PERFORMANCE_METRICS = (
    ("fps", "FPS", "higher"),
    ("median_ms", "Median frame time (ms)", "lower"),
    ("p95_ms", "P95 frame time (ms)", "lower"),
    ("p99_ms", "P99 frame time (ms)", "lower"),
    ("max_ms", "Maximum frame time (ms)", "lower"),
    ("frames_over_250ms", "Frames over 250 ms", "lower"),
    ("frames_over_500ms", "Frames over 500 ms", "lower"),
    ("frames_over_1000ms", "Frames over 1000 ms", "lower"),
)

RESOURCE_METRICS = (
    ("card_vram_mb", "Card VRAM (MB)"),
    ("process_vram_mb", "Process VRAM (MB)"),
    ("working_set_mb", "Working set (MB)"),
    ("busy_threads", "Busy threads"),
)

IDENTITY_KEYS = (
    ("game_sha256", "game build"),
    ("save_sha256", "save"),
    ("presentmon_sha256", "PresentMon binary"),
    ("presentmon_version", "PresentMon version"),
)

HOST_KEYS = (
    ("gpu", "GPU"),
    ("driver", "GPU driver"),
    ("cpu", "CPU"),
    ("ram_bytes", "RAM"),
    ("os", "OS"),
    ("windows_build", "Windows build"),
)


def _get(value: Any, *keys: str) -> Any:
    for key in keys:
        if not isinstance(value, dict):
            return None
        value = value.get(key)
    return value


def _number(value: Any) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    result = float(value)
    return result if math.isfinite(result) else None


def _metric_number(value: Any) -> float | None:
    if isinstance(value, dict):
        return _number(value.get("median"))
    return _number(value)


def _short_hash(value: Any) -> str | None:
    if isinstance(value, str) and value:
        return value[:12]
    return None


def _report_info(report: dict) -> dict:
    return {
        "tag": report.get("tag"),
        "status": report.get("status"),
        "scene_id": report.get("scene_id"),
        "console": report.get("console"),
        "larp_sha256": _short_hash(_get(report, "identity", "larp_sha256")),
        "gpu": _get(report, "host", "gpu"),
        "driver": _get(report, "host", "driver"),
    }


def _compare_metric(
    baseline: dict,
    candidate: dict,
    key: str,
    label: str,
    direction: str,
    threshold_percent: float,
    category: str,
) -> dict:
    before_raw = _get(baseline, "metrics", key)
    after_raw = _get(candidate, "metrics", key)
    before = _metric_number(before_raw)
    after = _metric_number(after_raw)

    if before is None or after is None:
        assessment = "unavailable"
        delta = None
        change_percent = None
    else:
        delta = after - before
        change_percent = None if before == 0 else delta / abs(before) * 100.0
        if direction == "informational":
            assessment = "unchanged" if delta == 0 else "informational"
        elif delta == 0:
            assessment = "unchanged"
        elif change_percent is not None and abs(change_percent) < threshold_percent:
            assessment = "unchanged"
        elif direction == "higher":
            assessment = "improved" if delta > 0 else "regressed"
        else:
            assessment = "improved" if delta < 0 else "regressed"

    return {
        "key": key,
        "label": label,
        "category": category,
        "direction": direction,
        "baseline": before_raw,
        "candidate": after_raw,
        "baseline_value": before,
        "candidate_value": after,
        "delta": round(delta, 4) if delta is not None else None,
        "change_percent": round(change_percent, 2) if change_percent is not None else None,
        "assessment": assessment,
    }


def compare_reports(
    baseline: dict,
    candidate: dict,
    *,
    threshold_percent: float = 5.0,
    allow_mismatch: bool = False,
) -> dict:
    """Compare two analyzer reports without treating unlike runs as equivalent."""
    if not math.isfinite(threshold_percent) or threshold_percent < 0:
        raise ValueError("threshold_percent must be a finite, non-negative number")
    if baseline.get("schema") != REPORT_SCHEMA or candidate.get("schema") != REPORT_SCHEMA:
        raise ValueError(f"both inputs must use schema {REPORT_SCHEMA}")

    mismatches: list[str] = []
    warnings: list[str] = []

    for key, label in (("scene_id", "scene"), ("console", "console profile")):
        before = baseline.get(key)
        after = candidate.get(key)
        if before is None or after is None:
            warnings.append(f"{label} identity is missing from one or both reports")
        elif before != after:
            mismatches.append(f"{label} differs: {before!r} vs {after!r}")

    for key, label in IDENTITY_KEYS:
        before = _get(baseline, "identity", key)
        after = _get(candidate, "identity", key)
        if before is None or after is None:
            warnings.append(f"{label} identity is missing from one or both reports")
        elif before != after:
            mismatches.append(f"{label} differs")

    for key, label in HOST_KEYS:
        before = _get(baseline, "host", key)
        after = _get(candidate, "host", key)
        if before is None or after is None:
            warnings.append(f"{label} is missing from one or both reports")
        elif before != after:
            mismatches.append(f"{label} differs: {before!r} vs {after!r}")

    for key, label in (("settings_sha256", "settings"), ("options_sha256", "options")):
        before = _get(baseline, "identity", key)
        after = _get(candidate, "identity", key)
        if before != after:
            warnings.append(f"{label} hash differs; verify that this is the intended A/B change")

    before_env = baseline.get("env") if isinstance(baseline.get("env"), dict) else {}
    after_env = candidate.get("env") if isinstance(candidate.get("env"), dict) else {}
    changed_env = sorted(
        key for key in set(before_env) | set(after_env) if before_env.get(key) != after_env.get(key)
    )
    if changed_env:
        warnings.append("environment overrides differ: " + ", ".join(changed_env))

    if baseline.get("extra_args") != candidate.get("extra_args"):
        warnings.append("extra command-line arguments differ")

    before_larp = _get(baseline, "identity", "larp_sha256")
    after_larp = _get(candidate, "identity", "larp_sha256")
    if before_larp and before_larp == after_larp:
        warnings.append("Larp binary hashes are identical; this comparison may not test a new build")

    for path, label in (
        (("measure_sec",), "requested measurement window"),
        (("capture", "seconds"), "captured duration"),
    ):
        before = _number(_get(baseline, *path))
        after = _number(_get(candidate, *path))
        if before is None or after is None:
            message = f"{label} is missing from one or both reports"
            if path == ("capture", "seconds"):
                mismatches.append(message)
            else:
                warnings.append(message)
            continue
        denominator = max(abs(before), abs(after))
        if denominator and abs(after - before) / denominator > 0.05:
            mismatches.append(
                f"{label} differs by more than 5%: baseline {before:g}s, candidate {after:g}s"
            )

    capture_ok = True
    for name, report in (("baseline", baseline), ("candidate", candidate)):
        if report.get("status") != "pass":
            warnings.append(f"{name} report status is {report.get('status')!r}, not 'pass'")
            capture_ok = False
        if _get(report, "capture", "valid") is not True:
            warnings.append(f"{name} capture is not marked valid")
            capture_ok = False

    comparable = capture_ok and (allow_mismatch or not mismatches)
    if mismatches and allow_mismatch:
        warnings.append("comparability mismatches were explicitly allowed; interpret the comparison cautiously")

    metrics = [
        _compare_metric(baseline, candidate, key, label, direction, threshold_percent, "performance")
        for key, label, direction in PERFORMANCE_METRICS
    ]
    metrics.extend(
        _compare_metric(baseline, candidate, key, label, "informational", threshold_percent, "resource")
        for key, label in RESOURCE_METRICS
    )

    performance_results = [
        metric["assessment"]
        for metric in metrics
        if metric["category"] == "performance" and metric["assessment"] != "unavailable"
    ]
    if not comparable or not performance_results:
        verdict = "inconclusive"
    else:
        improved = "improved" in performance_results
        regressed = "regressed" in performance_results
        if improved and regressed:
            verdict = "mixed"
        elif regressed:
            verdict = "regressed"
        elif improved:
            verdict = "improved"
        else:
            verdict = "unchanged"

    return {
        "schema": COMPARE_SCHEMA,
        "baseline": _report_info(baseline),
        "candidate": _report_info(candidate),
        "comparable": comparable,
        "allow_mismatch": allow_mismatch,
        "mismatches": mismatches,
        "warnings": warnings,
        "threshold_percent": threshold_percent,
        "metrics": metrics,
        "verdict": verdict,
    }


def _display_value(value: Any) -> str:
    number = _metric_number(value)
    if number is not None:
        return f"{number:.3f}".rstrip("0").rstrip(".")
    return "n/a"


def _display_percent(value: Any) -> str:
    if value is None:
        return "n/a"
    return f"{value:+.2f}%"


def write_summary_md(path: Path, result: dict) -> None:
    baseline = result["baseline"]
    candidate = result["candidate"]
    lines = [
        "# Measurement comparison",
        "",
        f"- Baseline: {baseline.get('tag') or 'unknown'} ({baseline.get('status') or 'unknown'})",
        f"- Candidate: {candidate.get('tag') or 'unknown'} ({candidate.get('status') or 'unknown'})",
        f"- Scene/profile: {candidate.get('scene_id') or 'unknown'} / {candidate.get('console') or 'unknown'}",
        f"- GPU: {candidate.get('gpu') or 'unknown'} ({candidate.get('driver') or 'unknown'})",
        f"- Verdict: **{result['verdict']}**",
        f"- Comparable: {'yes' if result['comparable'] else 'no'}",
        f"- Threshold: {result['threshold_percent']:.2f}%",
        "",
        "Negative change percentages mean the candidate value is lower. For FPS, positive is better; for frame-time and hitch metrics, negative is better.",
        "",
        "| Metric | Baseline | Candidate | Change | Assessment |",
        "|---|---:|---:|---:|---|",
    ]
    for metric in result["metrics"]:
        lines.append(
            f"| {metric['label']} | {_display_value(metric['baseline'])} | "
            f"{_display_value(metric['candidate'])} | {_display_percent(metric['change_percent'])} | "
            f"{metric['assessment']} |"
        )

    if result["mismatches"]:
        lines.extend(["", "## Identity mismatches", ""])
        lines.extend(f"- {item}" for item in result["mismatches"])
    if result["warnings"]:
        lines.extend(["", "## Warnings", ""])
        lines.extend(f"- {item}" for item in result["warnings"])

    path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")


def load_report(path: Path) -> dict:
    try:
        report = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"cannot read report {path}: {exc}") from exc
    if not isinstance(report, dict) or report.get("schema") != REPORT_SCHEMA:
        raise ValueError(f"{path} is not a {REPORT_SCHEMA} report")
    if not isinstance(report.get("metrics"), dict):
        raise ValueError(f"{path} has no metrics object")
    return report


def _same_file(left: Path, right: Path) -> bool:
    # Hard links can have different resolved paths. New outputs have no file ID yet.
    try:
        return left.samefile(right)
    except FileNotFoundError:
        return left.resolve() == right.resolve()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="compare.py",
        description="Compare two redacted tools/measure reports and flag meaningful frame-time changes.",
    )
    parser.add_argument("baseline", help="baseline .report.json")
    parser.add_argument("candidate", help="candidate .report.json")
    parser.add_argument("--threshold-percent", type=float, default=5.0,
                        help="minimum relative change to count as improved/regressed (default: 5)")
    parser.add_argument("--allow-mismatch", action="store_true",
                        help="compare even when scene, console, game, save, host, PresentMon identity, or measurement duration differs")
    parser.add_argument("--report", help="output comparison JSON (default: beside candidate report)")
    parser.add_argument("--summary-md", help="output Markdown summary (default: beside candidate report)")
    parser.add_argument("--fail-on-regression", action="store_true",
                        help="exit 3 when any performance metric regresses beyond the threshold")
    args = parser.parse_args(argv)

    if not math.isfinite(args.threshold_percent) or args.threshold_percent < 0:
        parser.error("--threshold-percent must be a finite, non-negative number")

    baseline_path = Path(args.baseline)
    candidate_path = Path(args.candidate)
    try:
        baseline = load_report(baseline_path)
        candidate = load_report(candidate_path)
        result = compare_reports(
            baseline,
            candidate,
            threshold_percent=args.threshold_percent,
            allow_mismatch=args.allow_mismatch,
        )
        report_path = Path(args.report) if args.report else candidate_path.with_name(
            candidate_path.stem + ".compare.json"
        )
        summary_path = Path(args.summary_md) if args.summary_md else candidate_path.with_name(
            candidate_path.stem + ".compare.md"
        )
        for output in (report_path, summary_path):
            if _same_file(output, baseline_path) or _same_file(output, candidate_path):
                raise ValueError("output paths must not overwrite either input report")
        if _same_file(report_path, summary_path):
            raise ValueError("JSON and Markdown output paths must be different")
        report_path.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n",
                               encoding="utf-8", newline="\n")
        write_summary_md(summary_path, result)
    except (OSError, ValueError) as exc:
        print(f"compare.py: {exc}", file=sys.stderr)
        return 2

    print(summary_path.read_text(encoding="utf-8"), end="")
    print(f"Wrote {report_path} and {summary_path}", file=sys.stderr)

    if not result["comparable"]:
        return 2
    if args.fail_on_regression and result["verdict"] in ("regressed", "mixed"):
        return 3
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
