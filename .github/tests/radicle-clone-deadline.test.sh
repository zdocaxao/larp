#!/usr/bin/env bash
# Exercise the exact workflow block with mock Radicle commands and a fake clock.
set -euo pipefail

workflow=${1:-"$(dirname "$0")/../workflows/radicle-mirror.yml"}
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
awk '/# BEGIN bounded-clone/{copy=1;next} /# END bounded-clone/{copy=0} copy {sub(/^          /,""); print}' \
  "$workflow" > "$scratch/clone.sh"
bash -n "$scratch/clone.sh"
if [[ ! -s "$scratch/clone.sh" ]]; then
  echo 'FAIL: bounded clone block not found' >&2
  exit 1
fi

export RAD_RID=rad:test KEDR_SEED=kedr@seed IRIS_SEED=iris@seed
export ROSA_SEED=rosa@seed LIW_SEED=liw@seed BRAVO_SEED=bravo@seed
export PATH="$scratch:$PATH"

cat > "$scratch/date" <<'STUB'
#!/usr/bin/env bash
cat "$CLOCK"
STUB

cat > "$scratch/sleep" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
now=$(cat "$CLOCK")
printf '%s\n' "$((now + $1))" > "$CLOCK"
echo "sleep $1" >> "$CALLS"
STUB

cat > "$scratch/rad" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo "rad $*" >> "$CALLS"
advance() {
  local now
  now=$(cat "$CLOCK")
  printf '%s\n' "$((now + $1))" > "$CLOCK"
}
if [[ $1 == clone ]]; then
  cap=0
  while (($#)); do
    if [[ $1 == --timeout ]]; then
      cap=${2%sec}
      break
    fi
    shift
  done
  # Each failed clone leaves partial output. The next clone must start clean.
  if [[ -e larp ]]; then
    echo 'unexpected partial clone' >> "$CALLS"
    exit 2
  fi
  mkdir larp
  case "$MODE" in
    late)
      if [[ $cap == 240 ]]; then
        advance 120
        touch larp/ready
        exit 0
      fi
      advance 1
      exit 1
      ;;
    refuse)
      advance 1
      exit 1
      ;;
    hang)
      advance "$cap"
      exit 124
      ;;
  esac
fi
advance 1
exit 0
STUB

cat > "$scratch/timeout" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo "timeout $*" >> "$CALLS"
outer=false
if [[ $1 == --kill-after=5s && $2 == 595s && $3 == bash ]]; then
  outer=true
  if [[ $MODE == timeout ]]; then
    exit 124
  fi
fi
grace=${1#*=}
grace=${grace%s}
cap=${2%s}
shift 2
if [[ $1 == sleep && $2 =~ ^[0-9]+$ ]] && (( $2 > cap )); then
  sleep "$cap"
  status=124
else
  set +e
  "$@"
  status=$?
  set -e
fi
if (( status == 124 )); then
  now=$(cat "$CLOCK")
  printf '%s\n' "$((now + grace))" > "$CLOCK"
fi
if [[ $outer == true ]]; then
  cat "$CLOCK" > "$PHASE_CLOCK"
fi
exit "$status"
STUB
chmod +x "$scratch/date" "$scratch/rad" "$scratch/sleep" "$scratch/timeout"

run_phase() {
  export MODE=$1 CALLS="$scratch/$1.calls" CLOCK="$scratch/$1.clock" PHASE_CLOCK="$scratch/$1.phase-clock"
  printf '1000\n' > "$CLOCK"
  mkdir "$scratch/run-$1"
  status=0
  (cd "$scratch/run-$1" && bash ../clone.sh) > "$scratch/$1.out" 2>&1 || status=$?
  grep -q '^timeout --kill-after=5s 595s bash -euo pipefail -c ' "$CALLS"
  test "$(tail -n 1 "$CALLS")" = 'rad node stop'
  if grep -q 'unexpected partial clone' "$CALLS"; then
    echo 'FAIL: a retry reused a partial clone' >&2
    exit 1
  fi
}

# A refused session is quick: all four passes run, with three 45-second waits.
run_phase refuse
test "$status" -eq 1
test "$(grep -c '^rad clone ' "$CALLS")" -eq 20
test "$(grep -c '^rad node start' "$CALLS")" -eq 4
test "$(grep -c '^rad node stop' "$CALLS")" -eq 4
grep -q 'clone phase exit 1' "$scratch/refuse.out"
grep -q '^timeout --kill-after=1s 16s rad node connect ' "$CALLS"
grep -q '^timeout --kill-after=1s 45s rad clone ' "$CALLS"
grep -q '^timeout --kill-after=1s 240s rad clone ' "$CALLS"
test "$(( $(cat "$CLOCK") - 1000 ))" -lt 570
echo 'PASS: four quick-refusal passes run within the shared deadline'

# A real clone that only succeeds on the final pass gets the full 240-second cap.
run_phase late
test "$status" -eq 0
test -f "$scratch/run-late/larp/ready"
test "$(grep -c '^rad clone ' "$CALLS")" -eq 16
test "$(grep -c '^rad node start' "$CALLS")" -eq 4
grep -q '^timeout --kill-after=1s 240s rad clone ' "$CALLS"
echo 'PASS: a late 240-second clone can succeed on the final pass'

# Hanging clones consume the same deadline; the phase stops before starting
# another pass that cannot finish inside the remaining budget.
run_phase hang
test "$status" -eq 1
test "$(grep -c '^rad clone ' "$CALLS")" -eq 10
test "$(grep -c '^rad node start' "$CALLS")" -eq 2
test "$(( $(cat "$PHASE_CLOCK") - 1000 ))" -le 570
grep -q 'clone phase exit 1' "$scratch/hang.out"
echo 'PASS: slow seeds cannot outlive the 570-second shared phase budget'

# The outer timeout is reported and the node is still stopped by the EXIT trap.
run_phase timeout
test "$status" -eq 1
grep -q 'clone phase exit 124' "$scratch/timeout.out"
if grep -q '^rad clone ' "$CALLS"; then
  echo 'FAIL: clone ran after the phase timed out' >&2
  exit 1
fi
echo 'PASS: an outer timeout is reported and the node is stopped'
