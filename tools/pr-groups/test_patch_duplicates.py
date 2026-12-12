import io
import shutil
import subprocess
import unittest
from unittest import mock

import patch_duplicates


REQUIRES_VERBATIM = unittest.skipUnless(
    shutil.which("git") and subprocess.run(
        ["git", "patch-id", "--verbatim"], input=b"", capture_output=True
    ).returncode == 0,
    "requires Git 2.39+ (`git patch-id --verbatim`)",
)


PATCH_A = """diff --git a/src/value.rs b/src/value.rs
index 1111111..2222222 100644
--- a/src/value.rs
+++ b/src/value.rs
@@ -10,2 +10,2 @@
-old_value()
+new_value()
 keep()
"""

PATCH_A_MOVED = """diff --git a/src/value.rs b/src/value.rs
index aaaaaaa..bbbbbbb 100644
--- a/src/value.rs
+++ b/src/value.rs
@@ -90,2 +90,2 @@
-old_value()
+new_value()
 keep()
"""

PATCH_OTHER = """diff --git a/src/other.rs b/src/other.rs
index 1111111..2222222 100644
--- a/src/other.rs
+++ b/src/other.rs
@@ -10,2 +10,2 @@
-old_value()
+different_value()
 keep()
"""


@REQUIRES_VERBATIM
class PatchIdTests(unittest.TestCase):
    def test_empty_diff_has_no_patch_id(self):
        self.assertIsNone(patch_duplicates.verbatim_patch_id(""))

    def test_verbatim_patch_id_ignores_hunk_line_offsets(self):
        self.assertEqual(
            patch_duplicates.verbatim_patch_id(PATCH_A),
            patch_duplicates.verbatim_patch_id(PATCH_A_MOVED),
        )

    def test_whitespace_changes_are_not_collapsed(self):
        whitespace = PATCH_A.replace("-old_value()", "- old_value()").replace("+new_value()", "+ new_value()")
        self.assertNotEqual(patch_duplicates.verbatim_patch_id(PATCH_A), patch_duplicates.verbatim_patch_id(whitespace))

    def test_different_file_or_change_has_a_different_patch_id(self):
        self.assertNotEqual(
            patch_duplicates.verbatim_patch_id(PATCH_A),
            patch_duplicates.verbatim_patch_id(PATCH_OTHER),
        )

    def test_line_endings_match_git_verbatim_byte_for_byte(self):
        ids = set()
        for ending in ("\n", "\r\n", "\r"):
            patch = PATCH_A.replace("+new_value()\n", "+new_value()" + ending)
            raw = patch.encode("utf-8")
            direct = subprocess.check_output(["git", "patch-id", "--verbatim"], input=raw)
            expected = direct.split()[0].decode("ascii")
            ids.add(expected)
            for value in (patch, raw):
                with self.subTest(ending=ending, kind=type(value).__name__):
                    self.assertEqual(patch_duplicates.verbatim_patch_id(value), expected)
        self.assertEqual(len(ids), 3)

    def test_multiple_patches_cannot_match_on_the_first_id_alone(self):
        patches = "commit " + "1" * 40 + "\n" + PATCH_A + "commit " + "2" * 40 + "\n" + PATCH_OTHER
        with self.assertRaisesRegex(RuntimeError, "multiple patch IDs"):
            patch_duplicates.verbatim_patch_id(patches)


class DiffBytesTests(unittest.TestCase):
    def test_fetch_diff_returns_gh_output_without_text_normalization(self):
        expected = b"diff --git a/file b/file\r\n+value\r\n+\xff\r"
        completed = subprocess.CompletedProcess(
            args=["gh", "pr", "diff", "10"],
            returncode=0,
            stdout=expected,
            stderr=b"",
        )
        with mock.patch("patch_duplicates.subprocess.run", return_value=completed) as run:
            self.assertEqual(patch_duplicates.fetch_diff("owner/repo", 10), expected)
        self.assertFalse(run.call_args.kwargs.get("text"))
        self.assertIsNone(run.call_args.kwargs.get("encoding"))


@REQUIRES_VERBATIM
class CompareTests(unittest.TestCase):
    def test_groups_matching_patch_id_candidates(self):
        result = patch_duplicates.compare_diffs({
            10: PATCH_A,
            11: PATCH_A_MOVED,
            12: PATCH_OTHER,
            13: "",
        })
        self.assertEqual(result["matches"], [[10, 11]])
        self.assertEqual(
            result["pull_requests"],
            [
                {"number": 10, "patch_id": patch_duplicates.verbatim_patch_id(PATCH_A)},
                {"number": 11, "patch_id": patch_duplicates.verbatim_patch_id(PATCH_A_MOVED)},
                {"number": 12, "patch_id": patch_duplicates.verbatim_patch_id(PATCH_OTHER)},
                {"number": 13, "patch_id": None},
            ],
        )

    def test_report_warns_that_patch_ids_are_not_semantic_proof(self):
        report = patch_duplicates.render_report(patch_duplicates.compare_diffs({10: PATCH_A, 11: PATCH_A_MOVED}))
        self.assertIn("do not compare all context", report)
        self.assertIn("do not prove semantic equivalence", report)
        self.assertIn("does not detect partial overlap", report)
        self.assertIn("#10, #11", report)


@REQUIRES_VERBATIM
class MainTests(unittest.TestCase):
    def test_main_returns_three_when_matching_prs_are_found(self):
        with mock.patch.object(patch_duplicates, "fetch_diff", side_effect=[PATCH_A, PATCH_A_MOVED]):
            with mock.patch("sys.stdout", new_callable=io.StringIO):
                self.assertEqual(patch_duplicates.main(["--pr", "10", "11"]), 3)

    def test_main_returns_zero_when_no_matching_prs_are_found(self):
        with mock.patch.object(patch_duplicates, "fetch_diff", side_effect=[PATCH_A, PATCH_OTHER]):
            with mock.patch("sys.stdout", new_callable=io.StringIO):
                self.assertEqual(patch_duplicates.main(["--pr", "10", "11"]), 0)


class CompatibilityTests(unittest.TestCase):
    def run_failure(self, *responses):
        stderr = io.StringIO()
        with mock.patch("patch_duplicates.subprocess.run", side_effect=responses) as run:
            with mock.patch("sys.stderr", stderr):
                self.assertEqual(patch_duplicates.main(["--pr", "10", "11"]), 1)
        self.assertEqual(run.call_count, len(responses))
        self.assertNotIn("Traceback", stderr.getvalue())
        return stderr.getvalue()

    def test_main_reports_old_git_before_fetching_prs(self):
        unsupported = subprocess.CompletedProcess(["git"], 129, b"", b"unknown option")
        self.assertIn("Git 2.39 or newer", self.run_failure(unsupported))

    def test_main_reports_missing_git_executable_without_calling_it_old_git(self):
        message = self.run_failure(FileNotFoundError("git"))
        self.assertIn("git executable not found", message)
        self.assertNotIn("Git 2.39", message)

    def test_main_reports_missing_gh_executable_without_a_traceback(self):
        probe = subprocess.CompletedProcess(["git"], 0, b"", b"")
        self.assertIn("gh executable not found", self.run_failure(probe, FileNotFoundError("gh")))

    def test_git_launch_can_fail_after_a_successful_probe(self):
        probe = subprocess.CompletedProcess(["git"], 0, b"", b"")
        diff = subprocess.CompletedProcess(["gh"], 0, PATCH_A.encode(), b"")
        message = self.run_failure(probe, diff, diff, PermissionError("denied"))
        self.assertIn("could not run git", message)

    def test_other_git_errors_are_not_reported_as_old_git(self):
        failure = subprocess.CompletedProcess(["git"], 128, b"", b"bad config\xff")
        self.assertIn("bad config", self.run_failure(failure))

    def test_gh_failure_identifies_the_pr_even_without_stderr(self):
        probe = subprocess.CompletedProcess(["git"], 0, b"", b"")
        failure = subprocess.CompletedProcess(["gh"], 1, b"", b"")
        self.assertIn("gh pr diff #10 failed: exit code 1", self.run_failure(probe, failure))


if __name__ == "__main__":
    unittest.main()
