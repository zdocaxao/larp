"""Tests of check_markdown_xml.py (#4971)."""

import contextlib
import io
import os
import tempfile
import unittest

import check_markdown_xml as check


class Findings(unittest.TestCase):
    def test_the_form_feed_of_4971_is_found_where_it_is(self):
        # `bin\fsr` with `\f` turned into a form feed, on the second line.
        self.assertEqual(check.findings(b"# Notes\nfolder (`bin\x0csr`)\n"), [(2, 13, 0x0C)])

    def test_tab_lf_and_cr_are_allowed(self):
        self.assertEqual(check.findings(b"a\tb\r\nc\n"), [])

    def test_every_other_c0_control_is_found(self):
        allowed = {0x09, 0x0A, 0x0D}
        for byte in range(0x20):
            with self.subTest(byte=byte):
                found = check.findings(b"x" + bytes([byte]) + b"y")
                self.assertEqual(found, [] if byte in allowed else [(1, 2, byte)])

    def test_delete_and_utf8_text_are_allowed(self):
        self.assertEqual(check.findings("\x7f ü – 漢字\n".encode("utf-8")), [])

    def test_u_fffe_and_u_ffff_are_found(self):
        self.assertEqual(check.findings("a\ufffe\nb\uffff".encode("utf-8")), [(1, 2, 0xFFFE), (2, 2, 0xFFFF)])

    def test_the_characters_beside_them_are_allowed(self):
        # U+FFFD (EF BF BD), U+FFBF (EF BE BF) and U+10FFFF are XML 1.0 characters.
        self.assertEqual(check.findings("\ufffd\uffbf\U0010ffff".encode("utf-8")), [])

    def test_the_column_counts_characters_not_bytes(self):
        # Two dashes of three bytes each before the form feed.
        self.assertEqual(check.findings("––\x0c".encode("utf-8")), [(1, 3, 0x0C)])


class Main(unittest.TestCase):
    def run_main(self, paths, stdin=None):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main(paths, stdin)
        return code, out.getvalue()

    def run_on(self, data):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "notes.md")
            with open(path, "wb") as f:
                f.write(data)
            return self.run_main([path])

    def test_a_clean_file_passes(self):
        code, out = self.run_on(b"`bin\\fsr`, `bin\\dlss`\n")
        self.assertEqual(code, 0)
        self.assertNotIn("::error", out)

    def test_a_control_character_fails_with_its_place(self):
        code, out = self.run_on(b"ok\n`bin\x0csr`\n")
        self.assertEqual(code, 1)
        self.assertIn(",line=2,col=5::character U+000C", out)

    def test_a_release_body_on_stdin_is_checked(self):
        self.assertEqual(self.run_main(["-"], io.BytesIO(b"`bin\\fsr`\n"))[0], 0)
        code, out = self.run_main(["-"], io.BytesIO(b"`bin\x0csr`\n"))
        self.assertEqual(code, 1)
        self.assertIn("::error file=release notes,line=1,col=5::", out)

    def test_a_path_is_escaped_in_the_annotation(self):
        self.assertEqual(check._property("a,b:c%d"), "a%2Cb%3Ac%25d")


if __name__ == "__main__":
    unittest.main()
