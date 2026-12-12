"""The play launchers read `game-dir.txt` twice: as the dialog writes it, and as a user
who followed `1-Select-Game-Folder.bat`'s advice to create it by hand would.

`set /p` does not convert, so the text has to be read under a code page that matches how
the file was written. The dialog writes UTF-8 without a mark; Notepad writes the system
ANSI code page. These tests run the read block of each shipped launcher over both.
"""

import ctypes
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LAUNCHERS = Path(__file__).resolve().parents[2] / "docs" / "launchers"
PLAY = [
    "3-Play-SeriesS-KBM.bat",
    "3-Play-SeriesX-KBM.bat",
    "4-Play-SeriesS-Gamepad-Xbox.bat",
    "4-Play-SeriesX-Gamepad-Xbox.bat",
    "5-Play-SeriesS-Gamepad-PS.bat",
    "5-Play-SeriesX-Gamepad-PS.bat",
]
START = "rem game-dir.txt is UTF-8"
END = 'if not exist "%LARP_GAME_EXE%" ('
GAME = "game_scarlett_master.exe"
# A space and a letter outside ASCII. The dialog fixture keeps this name:
# UTF-8 encodes it on every host. The hand-written fixture picks its own
# letter (see CANDIDATES), because no one letter exists in every ANSI code
# page (\u00e9 is absent from CP932, CP949, CP950, CP874 and CP1251).
FOLDER = "game dir \u00e9"
CANDIDATES = "\u00e9\u00fc\u00df\u00f8\u03b1\u044f\u0e01\u05d0"


def read_block(launcher):
    """The launcher's own lines that turn game-dir.txt into LARP_GAME_EXE."""
    lines = launcher.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if line.startswith(START))
    end = next(i for i, line in enumerate(lines) if line.strip() == END)
    return "\r\n".join(lines[start:end])


def system_ansi():
    return ctypes.windll.kernel32.GetACP()


def _encodes(letter, acp):
    try:
        letter.encode("cp%d" % acp)
    except UnicodeEncodeError:
        return False
    return True


def resolves(block, root, data):
    """Write `data` as game-dir.txt and run `block` against it: does the game exe resolve?"""
    (root / "game-dir.txt").write_bytes(data)
    script = root / "read.bat"
    script.write_text(
        "@echo off\r\nsetlocal\r\n"
        'set "LARP_ROOT=%~1"\r\n'
        'if "%LARP_ROOT:~-1%"=="\\" set "LARP_ROOT=%LARP_ROOT:~0,-1%"\r\n'
        + block
        + '\r\nif exist "%LARP_GAME_EXE%" exit /b 0\r\nexit /b 1\r\n',
        encoding="utf-8",
    )
    done = subprocess.run(
        ["cmd", "/c", str(script), str(root)], capture_output=True, text=True
    )
    return done.returncode == 0


class GameDirEncoding(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if sys.platform != "win32":
            raise unittest.SkipTest("the launchers are batch files")
        cls.tmp = tempfile.TemporaryDirectory()
        cls.root = Path(cls.tmp.name)
        (cls.root / FOLDER).mkdir()
        (cls.root / FOLDER / GAME).write_bytes(b"")

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_every_launcher_reads_the_dialog_file(self):
        data = (str(self.root / FOLDER) + "\r\n").encode("utf-8")
        for name in PLAY:
            with self.subTest(launcher=name):
                self.assertTrue(resolves(read_block(LAUNCHERS / name), self.root, data))

    def test_every_launcher_reads_a_hand_written_file(self):
        acp = system_ansi()
        if acp == 65001:
            # The hand-written bytes are then the dialog bytes, so this case
            # would pass on the first read alone; the dialog test above is
            # the one that covers UTF-8 hosts.
            raise unittest.SkipTest("ACP is UTF-8: legacy bytes are the dialog bytes")
        letter = next((c for c in CANDIDATES if _encodes(c, acp)), None)
        if letter is None:
            raise unittest.SkipTest("no candidate letter encodes in the system ANSI code page")
        folder = self.root / ("game dir " + letter)
        folder.mkdir(exist_ok=True)
        (folder / GAME).write_bytes(b"")
        text = str(folder) + "\r\n"
        data = text.encode("cp%d" % acp)
        for name in PLAY:
            with self.subTest(launcher=name):
                self.assertTrue(resolves(read_block(LAUNCHERS / name), self.root, data))


if __name__ == "__main__":
    unittest.main()
