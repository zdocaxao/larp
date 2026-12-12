#!/usr/bin/env bash
# Tests that linux/screensaver-inhibit.py ends the command it runs when a
# TERM arrives while that command is being started: the moment after the
# child exists but before the helper knows it. D-Bus is a stand-in (a fake
# `gi` module), so no session bus is needed.
#
#   ./linux/tests/screensaver-inhibit.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
helper="$here/../screensaver-inhibit.py"
command -v python3 >/dev/null || { echo "skip: no python3"; exit 0; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/harness.py" <<'PY'
import os, signal, subprocess, sys, types, runpy
path, marker = sys.argv[1], sys.argv[2]
class V:
    def __init__(self, *a): pass
    def unpack(self): return (7,)
class Bus:
    def call_sync(self, *a): return V()
ns = types.SimpleNamespace
repo = types.ModuleType("gi.repository")
repo.Gio = ns(bus_get_sync=lambda *a: Bus(), BusType=ns(SESSION=0), DBusCallFlags=ns(NONE=0))
repo.GLib = ns(Variant=V, VariantType=V, Error=Exception)
sys.modules["gi"] = types.ModuleType("gi")
sys.modules["gi.repository"] = repo
real = subprocess.Popen
def racing(*a, **k):
    child = real(*a, **k)
    with open(marker, "w") as f:
        f.write(str(child.pid))
    os.kill(os.getpid(), signal.SIGTERM)  # before Popen's result is assigned
    return child
subprocess.Popen = racing
sys.argv = ["screensaver-inhibit.py", "test", "sleep", "30"]
try:
    runpy.run_path(path, run_name="__main__")
except SystemExit as e:
    with open(marker + ".code", "w") as f:
        f.write(str(e.code))
PY

# Output to /dev/null: a child left running would otherwise hold a pipe open.
python3 -I "$work/harness.py" "$helper" "$work/child.pid" >/dev/null 2>&1 </dev/null
code=$(cat "$work/child.pid.code")
pid=$(cat "$work/child.pid")
if kill -0 "$pid" 2>/dev/null; then
  kill "$pid"
  echo "FAIL: a TERM during the spawn left the command running (pid $pid)"
  exit 1
fi
[[ "$code" == 143 ]] || { echo "FAIL: exit $code, expected 143 (128 + TERM)"; exit 1; }
echo "ok: a TERM during the spawn ends the command too, exit 143"
