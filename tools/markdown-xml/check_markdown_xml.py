#!/usr/bin/env python3
"""Fail when Markdown text holds a character XML 1.0 forbids.

GitHub builds the releases.atom feed from the release notes, and a strict
feed reader rejects the whole feed at one character outside XML 1.0's
`Char`: a C0 control other than tab, LF and CR (#4971: a form feed, 0x0C,
where the text `\\f` of `bin\\fsr` was meant), or U+FFFE or U+FFFF. (The
surrogates, the rest of what `Char` leaves out, have no UTF-8 encoding.)

    python check_markdown_xml.py              # every tracked *.md file
    python check_markdown_xml.py a.md b.md    # the files named
    python check_markdown_xml.py - < notes    # text on stdin (a release body)
"""

import os
import re
import subprocess
import sys

# XML 1.0 allows tab (0x09), LF (0x0A) and CR (0x0D) of the C0 controls,
# and leaves out U+FFFE and U+FFFF (in UTF-8, EF BF BE and EF BF BF).
FORBIDDEN = re.compile(rb"[\x00-\x08\x0b\x0c\x0e-\x1f]|\xef\xbf[\xbe\xbf]")


def findings(data):
    """Each forbidden character in `data`: (line, column, code point),
    counted from 1; the column in characters, as GitHub's annotations count
    it."""
    found = []
    for m in FORBIDDEN.finditer(data):
        at = m.start()
        line_start = data.rfind(b"\n", 0, at) + 1
        column = len(data[line_start:at].decode("utf-8", "replace")) + 1
        found.append((data.count(b"\n", 0, at) + 1, column, ord(m.group().decode("utf-8"))))
    return found


def tracked_markdown():
    """The tracked Markdown files, as paths from the current folder (the
    repository's root in CI)."""
    root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True
    ).stdout.strip()
    out = subprocess.run(["git", "ls-files", "-z", "--", "*.md"], cwd=root, check=True, capture_output=True).stdout
    return [os.path.relpath(os.path.join(root, p)) for p in out.decode("utf-8").split("\0") if p]


def _property(value):
    """`value` escaped for a workflow command's property."""
    for raw, escaped in (("%", "%25"), ("\r", "%0D"), ("\n", "%0A"), (":", "%3A"), (",", "%2C")):
        value = value.replace(raw, escaped)
    return value


def main(paths, stdin=None):
    paths = paths or tracked_markdown()
    bad = 0
    for path in paths:
        if path == "-":
            data, name = (stdin or sys.stdin.buffer).read(), "release notes"
        else:
            with open(path, "rb") as f:
                data, name = f.read(), path
        for line, column, code in findings(data):
            print(
                f"::error file={_property(name)},line={line},col={column}::character U+{code:04X}: "
                "XML 1.0 forbids it, and a feed made from this text breaks on it"
            )
            bad += 1
    if bad:
        return 1
    print(f"No XML-forbidden characters in {len(paths)} Markdown texts.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
