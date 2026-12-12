import json
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

import memory_report
from frame_report import timestamp


def memory_line(stamp, private, working, available, headroom, extras=True):
    suffix = (
        "; host copies of title memory: 12 alive 256 MB, of them 3 windows outside buffers 64 MB; "
        "snapshot buffers kept: 5 reserving 128 MB; host textures: 8 alive 512 MB, "
        "4 placed in title memory; made so far: 20 upload buffers 1024 MB, "
        "4 shared buffers 512 MB, 6 card buffers 256 MB"
        if extras else ""
    )
    return (
        f"{stamp} DEBUG larp_gpu::copystat: memory: {private} MB private "
        f"({working} MB of it in memory; the PC has {available} MB free and "
        f"{headroom} MB left to commit){suffix}"
    )


def tee_wrap(line, width=79):
    return textwrap.wrap(line, width=width, break_long_words=True, break_on_hyphens=False)


class MemoryReportTests(unittest.TestCase):
    def test_parses_commit_resident_and_host_allocations(self):
        rows = list(memory_report.memory_samples([
            memory_line("2026-01-01T00:00:00Z", 8192, 4096, 1024, 6144),
        ]))
        self.assertEqual(len(rows), 1)
        row = rows[0]
        self.assertEqual(row["private_commit_mb"], 8192)
        self.assertEqual(row["working_set_mb"], 4096)
        self.assertEqual(row["available_physical_mb"], 1024)
        self.assertEqual(row["commit_headroom_mb"], 6144)
        self.assertEqual(row["host_copies_mb"], 256)
        self.assertEqual(row["snapshot_buffers_mb"], 128)
        self.assertEqual(row["host_textures_mb"], 512)
        self.assertEqual(row["upload_buffers_mb"], 1024)
        self.assertEqual(row["shared_buffers_mb"], 512)
        self.assertEqual(row["card_buffers_mb"], 256)

    def test_summary_uses_peaks_minima_and_per_field_coverage(self):
        rows = list(memory_report.memory_samples([
            memory_line("2026-01-01T00:00:00Z", 8192, 4096, 1024, 6144),
            memory_line("2026-01-01T00:00:01Z", 9216, 5120, 512, 2048, extras=False),
        ]))
        result = memory_report.summarize(rows)
        self.assertEqual(result["samples"], 2)
        self.assertEqual(result["peak_private_commit_mb"], 9216)
        self.assertEqual(result["peak_working_set_mb"], 5120)
        self.assertEqual(result["minimum_available_physical_mb"], 512)
        self.assertEqual(result["minimum_commit_headroom_mb"], 2048)
        self.assertEqual(result["peak_host_copies_mb"], 256)
        self.assertEqual(result["coverage"]["host_copies_mb"], 1)
        self.assertEqual(result["coverage"]["private_commit_mb"], 2)
        self.assertEqual(result["start"], rows[0]["utc"])
        self.assertEqual(result["end"], rows[-1]["utc"])

    def test_timestamp_window_is_inclusive_start_exclusive_end(self):
        start = timestamp("2026-01-01T00:00:01+00:00")
        end = timestamp("2026-01-01T00:00:03Z")
        rows = list(memory_report.memory_samples([
            memory_line("2026-01-01T00:00:00Z", 100, 80, 60, 40),
            memory_line("2026-01-01T00:00:01Z", 200, 160, 120, 80),
            memory_line("2026-01-01T00:00:03Z", 300, 240, 180, 120),
        ], start, end))
        self.assertEqual([row["private_commit_mb"] for row in rows], [200])

    def test_rejects_bad_timestamp_on_memory_line(self):
        with self.assertRaisesRegex(ValueError, "line 1"):
            list(memory_report.memory_samples([
                memory_line("not-a-timestamp", 100, 80, 60, 40),
            ]))

    def test_summary_rejects_empty_samples(self):
        with self.assertRaisesRegex(ValueError, "No matching"):
            memory_report.summarize([])

    def test_cli_writes_csv_and_json_and_labels_commit_correctly(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            log = root / "run.log"
            output = root / "memory"
            log.write_text(memory_line("2026-01-01T00:00:00Z", 8192, 4096, 1024, 6144) + "\n",
                           encoding="utf-8")
            result = subprocess.run(
                [sys.executable, memory_report.__file__, log,
                 "2026-01-01T00:00:00Z", "2026-01-01T00:00:01Z", output],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            csv_text = output.with_suffix(".csv").read_text(encoding="utf-8")
            json_data = json.loads(output.with_suffix(".json").read_text(encoding="utf-8"))
            self.assertIn("private_commit_mb", csv_text)
            self.assertNotIn("pagefile_bytes", json_data)
            self.assertEqual(json_data["peak_private_commit_mb"], 8192)
            self.assertEqual(len(json_data["series"]), 1)

    def test_cli_reads_logs_with_supported_encodings(self):
        records = [
            memory_line("2026-01-01T00:00:00Z", 200, 150, 800, 1800),
            memory_line("2026-01-01T00:00:01Z", 300, 220, 700, 1600),
        ]
        wrapped = "\r\n".join(
            chunk for record in records for chunk in tee_wrap(record)
        ) + "\r\n"
        logs = {
            "utf-8": wrapped.encode("utf-8"),
            "utf-8 with a mark": b"\xef\xbb\xbf" + wrapped.encode("utf-8"),
            "utf-16 le": b"\xff\xfe" + wrapped.encode("utf-16-le"),
            "utf-16 be": b"\xfe\xff" + wrapped.encode("utf-16-be"),
        }
        for name, data in logs.items():
            with self.subTest(log=name), tempfile.TemporaryDirectory() as folder:
                root = Path(folder)
                log = root / "run.log"
                output = root / "memory"
                log.write_bytes(data)
                result = subprocess.run(
                    [sys.executable, memory_report.__file__, log,
                     "2026-01-01T00:00:00Z", "2026-01-01T00:00:02Z", output],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                summary = json.loads(output.with_suffix(".json").read_text(encoding="utf-8"))
                self.assertEqual(summary["samples"], 2)
                self.assertEqual(summary["peak_private_commit_mb"], 300)
                self.assertEqual(summary["peak_card_buffers_mb"], 256)

    def test_cli_reassembles_79_column_private_boundary_in_supported_encodings(self):
        record = memory_line("2026-12-07T19:00:00.123456Z", 1234567, 2000, 3000, 4000)
        chunks = tee_wrap(record)
        self.assertNotIn(" MB private", chunks[0], chunks[0])
        self.assertTrue(chunks[1].startswith("private ("), chunks[1])
        wrapped = "\r\n".join(chunks) + "\r\n"
        logs = {
            "utf-8": wrapped.encode("utf-8"),
            "utf-8 with a mark": b"\xef\xbb\xbf" + wrapped.encode("utf-8"),
            "utf-16 le": b"\xff\xfe" + wrapped.encode("utf-16-le"),
            "utf-16 be": b"\xfe\xff" + wrapped.encode("utf-16-be"),
        }
        for name, data in logs.items():
            with self.subTest(log=name), tempfile.TemporaryDirectory() as folder:
                root = Path(folder)
                log = root / "run.log"
                output = root / "memory"
                log.write_bytes(data)
                result = subprocess.run(
                    [sys.executable, memory_report.__file__, log,
                     "2026-12-07T19:00:00Z", "2026-12-07T19:01:00Z", output],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                summary = json.loads(output.with_suffix(".json").read_text(encoding="utf-8"))
                self.assertEqual(summary["samples"], 1)
                self.assertEqual(summary["peak_private_commit_mb"], 1234567)
                self.assertEqual(summary["peak_working_set_mb"], 2000)

    def test_versioned_captures_keep_the_full_output_stem(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            log = root / "play.log"
            for version, private in (("v1.2.3", 200), ("v1.2.4", 260)):
                log.write_text(memory_line("2026-01-01T00:00:00Z", private, 150, 800, 1800),
                               encoding="utf-8")
                subprocess.run(
                    [sys.executable, memory_report.__file__, log,
                     "2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z", root / version],
                    check=True, capture_output=True,
                )
            for version, private in (("v1.2.3", 200), ("v1.2.4", 260)):
                self.assertTrue((root / (version + ".csv")).is_file())
                summary = json.loads((root / (version + ".json")).read_text(encoding="utf-8"))
                self.assertEqual(summary["peak_private_commit_mb"], private)

    def test_cli_does_not_create_outputs_for_empty_interval(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            log = root / "run.log"
            output = root / "memory"
            log.write_text(memory_line("2026-01-01T00:00:01Z", 200, 150, 800, 1800),
                           encoding="utf-8")
            result = subprocess.run(
                [sys.executable, memory_report.__file__, log,
                 "2026-01-01T00:00:00Z", "2026-01-01T00:00:01Z", output],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(result.returncode, 2)
            self.assertIn("No host memory samples in this UTC range", result.stderr)
            self.assertEqual(list(root.iterdir()), [log])

    def test_release_summary_cannot_supply_detailed_memory_counters(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            log = root / "play.log"
            log.write_text(
                "2026-01-01T00:00:00Z INFO larp_gpu::shadow: memory: process 120 MB "
                "private and resident; host copies of title memory 2 alive 10 MB\n",
                encoding="utf-8",
            )
            result = subprocess.run(
                [sys.executable, memory_report.__file__, log,
                 "2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z", root / "memory"],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(result.returncode, 2)
            self.assertIn("diagnostics build", result.stderr)
            self.assertIn("larp_gpu::copystat at DEBUG", result.stderr)
            self.assertEqual(list(root.iterdir()), [log])


if __name__ == "__main__":
    unittest.main()
