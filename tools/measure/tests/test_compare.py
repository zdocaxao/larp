"""Tests for tools/measure/compare.py; reports are synthetic and use no hardware."""

from __future__ import annotations

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import compare


def make_report(tag: str, **overrides) -> dict:
    report = {
        "schema": "larp-measure-report@1",
        "tag": tag,
        "utc": "2026-12-07T12:00:00Z",
        "scene_id": "town",
        "console": "series-s",
        "status": "pass",
        "exit_code": 0,
        "identity": {
            "larp_sha256": (tag[0] * 64),
            "larp_name": tag,
            "game_sha256": "a" * 64,
            "save_sha256": "b" * 64,
            "settings_sha256": "c" * 64,
            "options_sha256": "d" * 64,
            "presentmon_sha256": "e" * 64,
            "presentmon_version": "2.6.1",
        },
        "host": {
            "gpu": "Test GPU",
            "driver": "551.86",
            "cpu": "Test CPU",
            "ram_bytes": 34359738368,
            "os": "Windows-10",
            "windows_build": "10.0.19045",
            "python": "3.12.0",
        },
        "capture": {
            "valid": True,
            "reason": None,
            "load_s": 30.0,
            "seconds": 300.0,
            "presents": 18000,
            "samples": 18000,
            "samples_with_picture": 18000,
            "integrity": "ok",
            "presentmon_exit": 0,
            "title_exit_code": 0,
        },
        "metrics": {
            "fps": 60.0,
            "median_ms": 16.67,
            "p95_ms": 28.0,
            "p99_ms": 36.0,
            "max_ms": 180.0,
            "frames_over_250ms": 2,
            "frames_over_500ms": 0,
            "frames_over_1000ms": 0,
            "card_vram_mb": {"min": 4000.0, "median": 5000.0, "max": 6000.0},
            "process_vram_mb": {"min": 3000.0, "median": 4000.0, "max": 4500.0},
            "working_set_mb": {"min": 2000.0, "median": 2500.0, "max": 3000.0},
            "busy_threads": {"min": 1.0, "median": 2.0, "max": 3.0},
        },
        "measure_sec": 300,
        "env": {},
        "extra_args": "",
        "flags": [],
        "evidence": [],
        "source": {
            "summary_sha256": "1" * 64,
            "csv_sha256": "2" * 64,
            "log_sha256": "3" * 64,
        },
    }
    for key, value in overrides.items():
        report[key] = value
    return report


class CompareTests(unittest.TestCase):
    def test_improvement_uses_frame_time_and_fps_directions(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["metrics"].update({
            "fps": 63.0,
            "median_ms": 15.8,
            "p95_ms": 25.0,
            "p99_ms": 32.0,
        })

        result = compare.compare_reports(baseline, candidate, threshold_percent=3.0)

        self.assertTrue(result["comparable"])
        self.assertEqual(result["verdict"], "improved")
        metrics = {item["key"]: item for item in result["metrics"]}
        self.assertEqual(metrics["fps"]["assessment"], "improved")
        self.assertEqual(metrics["p95_ms"]["assessment"], "improved")

    def test_regression_and_mixed_verdict(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["metrics"]["p95_ms"] = 35.0
        candidate["metrics"]["max_ms"] = 240.0

        result = compare.compare_reports(baseline, candidate)

        self.assertEqual(result["verdict"], "regressed")
        self.assertEqual(
            next(item for item in result["metrics"] if item["key"] == "p95_ms")["assessment"],
            "regressed",
        )

        candidate["metrics"]["fps"] = 70.0
        mixed = compare.compare_reports(baseline, candidate)
        self.assertEqual(mixed["verdict"], "mixed")

    def test_identity_mismatch_is_inconclusive_unless_allowed(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["host"]["gpu"] = "Different GPU"

        result = compare.compare_reports(baseline, candidate)
        self.assertFalse(result["comparable"])
        self.assertEqual(result["verdict"], "inconclusive")
        self.assertTrue(any("GPU differs" in item for item in result["mismatches"]))

        allowed = compare.compare_reports(baseline, candidate, allow_mismatch=True)
        self.assertTrue(allowed["comparable"])
        self.assertIn("comparability mismatches were explicitly allowed", " ".join(allowed["warnings"]))

    def test_configuration_changes_are_warnings_not_identity_failures(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["identity"]["options_sha256"] = "f" * 64
        candidate["env"] = {"LARP_COPY_MEMO": "0"}

        result = compare.compare_reports(baseline, candidate)

        self.assertTrue(result["comparable"])
        self.assertTrue(any("options hash differs" in item for item in result["warnings"]))
        self.assertTrue(any("LARP_COPY_MEMO" in item for item in result["warnings"]))

    def test_resource_metrics_do_not_decide_performance_verdict(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["metrics"]["card_vram_mb"]["median"] = 4500.0
        candidate["metrics"]["working_set_mb"]["median"] = 2100.0

        result = compare.compare_reports(baseline, candidate)

        self.assertEqual(result["verdict"], "unchanged")
        card = next(item for item in result["metrics"] if item["key"] == "card_vram_mb")
        self.assertEqual(card["assessment"], "informational")
        self.assertEqual(card["change_percent"], -10.0)

    def test_capture_duration_mismatch_is_inconclusive_unless_allowed(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["capture"]["seconds"] = 600.0
        candidate["metrics"]["frames_over_250ms"] = 4

        result = compare.compare_reports(baseline, candidate)

        self.assertFalse(result["comparable"])
        self.assertEqual(result["verdict"], "inconclusive")
        self.assertTrue(any(
            "captured duration differs by more than 5%" in item
            for item in result["mismatches"]
        ))

        allowed = compare.compare_reports(baseline, candidate, allow_mismatch=True)
        self.assertTrue(allowed["comparable"])
        self.assertEqual(allowed["verdict"], "regressed")
        self.assertTrue(any(
            "comparability mismatches were explicitly allowed" in item
            for item in allowed["warnings"]
        ))

    def test_requested_measurement_window_mismatch_is_inconclusive(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate", measure_sec=600)

        result = compare.compare_reports(baseline, candidate)

        self.assertFalse(result["comparable"])
        self.assertEqual(result["verdict"], "inconclusive")
        self.assertTrue(any(
            "requested measurement window differs by more than 5%" in item
            for item in result["mismatches"]
        ))

    def test_missing_capture_duration_is_inconclusive(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["capture"]["seconds"] = None

        result = compare.compare_reports(baseline, candidate)

        self.assertFalse(result["comparable"])
        self.assertEqual(result["verdict"], "inconclusive")
        self.assertTrue(any(
            "captured duration is missing" in item
            for item in result["mismatches"]
        ))

    def test_duration_difference_within_five_percent_remains_comparable(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate", measure_sec=312)
        candidate["capture"]["seconds"] = 312.0

        result = compare.compare_reports(baseline, candidate)

        self.assertTrue(result["comparable"])
        self.assertEqual(result["verdict"], "unchanged")

    def test_invalid_capture_is_inconclusive(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        candidate["capture"]["valid"] = False

        result = compare.compare_reports(baseline, candidate)

        self.assertFalse(result["comparable"])
        self.assertEqual(result["verdict"], "inconclusive")

    def test_zero_baseline_is_handled_without_division(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        baseline["metrics"]["frames_over_250ms"] = 0
        candidate["metrics"]["frames_over_250ms"] = 1

        result = compare.compare_reports(baseline, candidate)
        metric = next(item for item in result["metrics"] if item["key"] == "frames_over_250ms")

        self.assertIsNone(metric["change_percent"])
        self.assertEqual(metric["assessment"], "regressed")
        self.assertEqual(result["verdict"], "regressed")

    def test_threshold_must_be_finite_and_non_negative(self):
        baseline = make_report("baseline")
        candidate = make_report("candidate")
        for threshold in (-1.0, float("nan"), float("inf")):
            with self.subTest(threshold=threshold):
                with self.assertRaises(ValueError):
                    compare.compare_reports(baseline, candidate, threshold_percent=threshold)

    def test_cli_refuses_to_overwrite_input_report(self):
        with tempfile.TemporaryDirectory(prefix="larp-compare-test-") as temp:
            directory = Path(temp)
            baseline_path = directory / "before.report.json"
            candidate_path = directory / "after.report.json"
            baseline_path.write_text(json.dumps(make_report("baseline")), encoding="utf-8")
            original = json.dumps(make_report("candidate"))
            candidate_path.write_text(original, encoding="utf-8")

            with contextlib.redirect_stderr(io.StringIO()):
                code = compare.main([
                    str(baseline_path), str(candidate_path), "--report", str(candidate_path)
                ])

            self.assertEqual(code, 2)
            self.assertEqual(candidate_path.read_text(encoding="utf-8"), original)

    def test_cli_refuses_hard_links_before_writing_either_output(self):
        for target in ("baseline", "candidate", "other output"):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as temp:
                directory = Path(temp)
                before, after = directory / "before.json", directory / "after.json"
                before.write_text(json.dumps(make_report("baseline")), encoding="utf-8")
                after.write_text(json.dumps(make_report("candidate")), encoding="utf-8")
                report, summary = directory / "compare.json", directory / "compare.md"
                report.write_bytes(b"previous report")
                linked = {"baseline": before, "candidate": after, "other output": report}[target]
                try:
                    summary.hardlink_to(linked)
                except (OSError, NotImplementedError) as exc:
                    self.skipTest(f"hard links unavailable: {exc}")
                original = {p: p.read_bytes() for p in (before, after, report, summary)}
                with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
                    code = compare.main([
                        str(before), str(after), "--report", str(report), "--summary-md", str(summary),
                    ])
                self.assertEqual(code, 2)
                for path, contents in original.items():
                    self.assertEqual(path.read_bytes(), contents)

    def test_cli_writes_json_and_markdown(self):
        with tempfile.TemporaryDirectory(prefix="larp-compare-test-") as temp:
            directory = Path(temp)
            baseline_path = directory / "before.report.json"
            candidate_path = directory / "after.report.json"
            baseline_path.write_text(json.dumps(make_report("baseline")), encoding="utf-8")
            candidate = make_report("candidate")
            candidate["metrics"]["p95_ms"] = 24.0
            candidate_path.write_text(json.dumps(candidate), encoding="utf-8")

            code = compare.main([str(baseline_path), str(candidate_path)])

            self.assertEqual(code, 0)
            self.assertTrue((directory / "after.report.compare.json").is_file())
            summary = (directory / "after.report.compare.md").read_text(encoding="utf-8")
            self.assertIn("Verdict: **improved**", summary)
            self.assertIn("P95 frame time", summary)


if __name__ == "__main__":
    unittest.main()
