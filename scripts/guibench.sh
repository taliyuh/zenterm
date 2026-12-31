#!/usr/bin/env bash
# GUI benchmark: program size, start, idle memory and wakeups with 1 and 8 tabs,
# and `cat` of a 150 MiB log.
# usage: scripts/guibench.sh target/release/zenterm <label>
#   CHECK=1   fail if zenterm got slow or heavy. CI runs this under Xvfb, without a
#             graphics card, so the limits leave room for a slow, busy machine.
# Opens zenterm windows (--standalone: saved session is not touched).
set -u
BIN=$1; LABEL=$2; S=${ZENTERM_BENCH_DIR:-${TMPDIR:-/tmp}/zenterm-bench}; mkdir -p "$S"
export XDG_STATE_HOME=$S/xdg-state
FAILED=0
SETTLE=12; SAMPLE=20 # seconds
[ -z "${CHECK:-}" ] || { SETTLE=8; SAMPLE=10; }
limit() { # what, value, "at most" or "at least", limit
  [ -n "${CHECK:-}" ] || return 0
  if awk -v v="$2" -v l="$4" -v how="$3" 'BEGIN { exit !(v != "" && (how == "at most" ? v <= l : v >= l)) }'; then
    echo "  ok: $1 is $2 ($3 $4)"
  else
    echo "  TOO MUCH: $1 is ${2:-unknown}, should be $3 $4"; FAILED=1
  fi
}
[ -f "$S/big.log" ] || python3 - "$S/big.log" <<'PY'
import random, sys
random.seed(1)
with open(sys.argv[1], "w") as f:
    n = 0
    while n < 150 * 1024 * 1024:
        c = random.choice(["31", "32", "33", "36", "0"])
        s = f"2026-12-17T20:47:{n%60:02d}Z \x1b[{c}mINFO\x1b[0m server: request handled path=/api/v1/items/{n%997} status=200 dur={n%13}ms\n"
        f.write(s); n += len(s)
PY
snap() { # main-thread ctxt, all-thread ctxt, cpu ticks
  local pid=$1 main all
  main=$(awk '/ctxt/{s+=$2}END{print s}' /proc/$pid/task/$pid/status)
  all=$(cat /proc/$pid/task/*/status 2>/dev/null | awk '/ctxt/{s+=$2}END{print s}')
  echo "$main $all $(awk '{print $14+$15}' /proc/$pid/stat)"
}
run_shell() { # shell command that writes a time to $S/ns; prints that time, or nothing after a minute
  rm -f "$S/ns"
  "$BIN" --standalone -e sh -c "$1" >/dev/null 2>&1 &
  local pid=$!
  local _
  for _ in $(seq 1 240); do [ -s "$S/ns" ] && break; sleep 0.25; done
  cat "$S/ns" 2>/dev/null
  kill $pid 2>/dev/null; wait $pid 2>/dev/null
}
median() { python3 -c "import statistics,sys; print(f'{statistics.median(map(int, sys.argv[1:])) / 1e9:.2f}')" "$@" 2>/dev/null; }

SIZE=$(awk -v b="$(stat -c %s "$BIN")" 'BEGIN { printf "%.1f", b / 1e6 }')
printf "%-9s program size: %s MB\n" "$LABEL" "$SIZE"
limit "program size in MB" "$SIZE" "at most" 8

T=()
for _ in 1 2 3; do
  START=$(date +%s%N)
  END=$(run_shell "date +%s%N > $S/ns; sleep 60")
  [ -n "$END" ] && T+=($((END - START)))
done
START=$(median "${T[@]}")
printf "%-9s start until the shell runs, median of 3: %ss\n" "$LABEL" "$START"
limit "start in seconds" "$START" "at most" 2

for N in 1 8; do
  ZENTERM_BENCH_TABS=$N "$BIN" --standalone >/dev/null 2>&1 &
  PID=$!; sleep $SETTLE
  RSS=$(($(awk '/VmRSS/{print $2}' /proc/$PID/status) / 1024))
  read -r m0 a0 c0 < <(snap $PID); sleep $SAMPLE; read -r m1 a1 c1 < <(snap $PID)
  kill $PID; wait $PID 2>/dev/null
  WAKE=$(awk -v d=$((m1 - m0)) -v s=$SAMPLE 'BEGIN { printf "%.1f", d / s }')
  CPU=$(((c1 - c0) * 10 / SAMPLE))
  printf "%-9s tabs=%d RSS=%4dMiB main_wakeups/s=%5.1f all_threads/s=%5.1f idle_cpu=%dms/s\n" \
    "$LABEL" $N $RSS "$WAKE" "$(awk -v d=$((a1 - a0)) -v s=$SAMPLE 'BEGIN { print d / s }')" $CPU
  limit "memory with $N tabs in MiB" $RSS "at most" 350
  # About 3 with a graphics card, 17 when the blinking cursor is drawn in software.
  limit "wakeups per second with $N tabs" "$WAKE" "at most" 40
  limit "idle processor time with $N tabs in ms per second" $CPU "at most" 50
done

T=()
for _ in 1 2 3; do
  NS=$(run_shell "s=\$(date +%s%N); cat $S/big.log; e=\$(date +%s%N); echo \$((e-s)) > $S/ns")
  [ -n "$NS" ] && T+=("$NS")
done
CAT=$(median "${T[@]}")
SPEED=$(awk -v t="$CAT" 'BEGIN { if (t > 0) printf "%.0f", 150 / t }')
printf "%-9s cat 150MiB median of 3: %ss = %s MiB/s  (runs: %s ns)\n" "$LABEL" "$CAT" "$SPEED" "${T[*]}"
limit "printing speed in MiB/s" "$SPEED" "at least" 30
exit $FAILED
