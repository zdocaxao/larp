from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from . import shader_replacement_audit as audit


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def write(self, root, relative, content):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        return path

    def test_compare_reports_added_removed_changed_and_unchanged(self):
        old = self.root / "old"
        new = self.root / "new"
        old.mkdir()
        new.mkdir()
        self.write(old, "same.compute.dxil", b"same")
        self.write(old, "changed.compute.dxil", b"old")
        self.write(old, "removed.compute.interface", b"removed")
        self.write(new, "same.compute.dxil", b"same")
        self.write(new, "changed.compute.dxil", b"new")
        self.write(new, "added.compute.dxil", b"added")

        result = audit.compare_directories(old, new)

        self.assertEqual([item["path"] for item in result["added"]], ["added.compute.dxil"])
        self.assertEqual([item["path"] for item in result["removed"]], ["removed.compute.interface"])
        self.assertEqual([item["path"] for item in result["changed"]], ["changed.compute.dxil"])
        self.assertEqual(result["unchanged"], ["same.compute.dxil"])
        self.assertEqual(result["old_files"], 3)
        self.assertEqual(result["new_files"], 3)
        self.assertEqual(len(result["changed"][0]["old"]["sha256"]), 64)

    def test_interface_summary_reports_pairs_missing_sidecars_and_orphans(self):
        result = audit.interface_summary([
            "a.compute.dxil",
            "a.compute.interface",
            "b.compute.dxil",
            "orphan.compute.interface",
            "nested/c.compute.dxil",
        ])

        self.assertEqual(result["dxil"], 3)
        self.assertEqual(result["interface"], 2)
        self.assertEqual(result["paired"], 1)
        self.assertEqual(result["dxil_without_interface"], [
            "b.compute.dxil",
            "nested/c.compute.dxil",
        ])
        self.assertEqual(result["orphan_interfaces"], ["orphan.compute.interface"])

    def test_interface_summary_pairs_mixed_case_extensions(self):
        result = audit.interface_summary([
            "a.DXIL",
            "a.INTERFACE",
            "b.dxil",
            "b.interface",
        ])

        self.assertEqual(result["dxil"], 2)
        self.assertEqual(result["interface"], 2)
        self.assertEqual(result["paired"], 2)
        self.assertEqual(result["dxil_without_interface"], [])
        self.assertEqual(result["orphan_interfaces"], [])

    def test_interface_summary_leaves_ambiguous_casefold_collisions_unpaired(self):
        result = audit.interface_summary(["a.DXIL", "A.dxil", "a.interface"])

        self.assertEqual(result["dxil"], 2)
        self.assertEqual(result["interface"], 1)
        self.assertEqual(result["paired"], 0)
        self.assertEqual(
            result["dxil_without_interface"],
            ["A.dxil", "a.DXIL"],
        )
        self.assertEqual(result["orphan_interfaces"], ["a.interface"])

    def test_parse_log_uses_latest_replacement_summary_and_sampler_line(self):
        log = self.root / "play.log"
        log.write_text(
            "shader replacements: folder read folder=old usable=80 with_structure_views=60 with_interface=5 refused=0\n"
            "static samplers: old ordering samplers=24\n"
            "shader replacements: folder read folder=new usable=87 with_structure_views=64 with_interface=7 refused=1\n"
            "static samplers: made first, in a fixed order (NVIDIA) samplers=25\n",
            encoding="utf-8",
        )

        result = audit.parse_log(log)

        self.assertEqual(result["shader_replacements"]["usable"], 87)
        self.assertEqual(result["shader_replacements"]["with_structure_views"], 64)
        self.assertEqual(result["shader_replacements"]["with_interface"], 7)
        self.assertEqual(result["shader_replacements"]["refused"], 1)
        self.assertIn("fixed order", result["static_samplers"])

    def test_parse_log_without_matching_lines_returns_none(self):
        log = self.root / "empty.log"
        log.write_text("normal startup\n", encoding="utf-8")

        self.assertEqual(
            audit.parse_log(log),
            {"shader_replacements": None, "static_samplers": None},
        )

    def test_json_cli_reports_package_diff_without_mutating_inputs(self):
        old = self.root / "old"
        new = self.root / "new"
        old.mkdir()
        new.mkdir()
        self.write(old, "keep.dxil", b"same")
        self.write(old, "remove.interface", b"old")
        self.write(new, "keep.dxil", b"same")
        self.write(new, "add.interface", b"new")
        before = {
            str(path): path.read_bytes()
            for root in (old, new)
            for path in root.rglob("*")
            if path.is_file()
        }

        result = subprocess.run(
            [
                sys.executable,
                str(Path(audit.__file__).resolve()),
                str(old),
                str(new),
                "--json",
            ],
            capture_output=True,
            text=True,
            check=False,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["diff"]["added"][0]["path"], "add.interface")
        self.assertEqual(report["diff"]["removed"][0]["path"], "remove.interface")
        after = {
            str(path): path.read_bytes()
            for root in (old, new)
            for path in root.rglob("*")
            if path.is_file()
        }
        self.assertEqual(before, after)

    def test_text_report_shows_sizes_and_hashes(self):
        old = self.root / "old"
        new = self.root / "new"
        old.mkdir()
        new.mkdir()
        self.write(old, "changed.dxil", b"old")
        self.write(old, "removed.interface", b"gone")
        self.write(new, "changed.dxil", b"new-content")
        self.write(new, "added.dxil", b"new")

        output = audit.format_report(audit.build_report(old, new))

        self.assertIn("added.dxil (3 bytes, sha256 ", output)
        self.assertIn("removed.interface (4 bytes, sha256 ", output)
        self.assertIn("changed.dxil (old 3 bytes, sha256 ", output)
        self.assertIn(" -> new 11 bytes, sha256 ", output)

    def test_cli_lists_unpaired_paths_only_in_verbose_text_and_json(self):
        old = self.root / "old"
        new = self.root / "new"
        for root in (old, new):
            self.write(root, "unchanged.dxil", b"same")
            self.write(root, "orphan.interface", b"same")
        self.write(new, "added.dxil", b"new")
        command = [sys.executable, str(audit.__file__), str(old), str(new)]

        brief = subprocess.check_output(command, text=True)
        self.assertIn("DXIL without interface=2, orphan interface=1", brief)
        self.assertIn("+ added.dxil", brief)
        self.assertNotIn("unchanged.dxil", brief)
        self.assertNotIn("orphan.interface", brief)

        verbose = subprocess.check_output(command + ["--verbose"], text=True)
        self.assertIn("new DXIL has no .interface: unchanged.dxil", verbose)
        self.assertIn("old orphan .interface: orphan.interface", verbose)

        report = json.loads(subprocess.check_output(command + ["--json"], text=True))
        self.assertEqual(report["old"]["interfaces"]["orphan_interfaces"], ["orphan.interface"])
        self.assertEqual(report["new"]["interfaces"]["dxil_without_interface"],
                         ["added.dxil", "unchanged.dxil"])

    def test_cli_rejects_missing_directory(self):
        result = subprocess.run(
            [
                sys.executable,
                str(Path(audit.__file__).resolve()),
                str(self.root / "missing"),
                str(self.root),
            ],
            capture_output=True,
            text=True,
            check=False,
        )

        self.assertEqual(result.returncode, 2)
        self.assertIn("not a directory", result.stderr)


if __name__ == "__main__":
    unittest.main()
