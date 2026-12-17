#!/usr/bin/env bash
# GUI benchmark: idle RSS/wakeups with 1 and 8 tabs, and `cat` of a 150 MiB log.
# usage: scripts/guibench.sh target/release/zenterm <label>
# Opens zenterm windows (--standalone: saved session is not touched).
set -u
BIN=$1; LABEL=$2; S=${ZENTERM_BENCH_DIR:-${TMPDIR:-/tmp}/zenterm-bench}; mkdir -p $S
export XDG_STATE_HOME=$S/xdg-state
[ -f $S/big.log ] || python3 - "$S/big.log" <<'PY'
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
for N in 1 8; do
  ZENTERM_BENCH_TABS=$N $BIN --standalone >/dev/null 2>&1 &
  PID=$!; sleep 12
  RSS=$(awk '/VmRSS/{print $2}' /proc/$PID/status)
  read m0 a0 c0 < <(snap $PID); sleep 20; read m1 a1 c1 < <(snap $PID)
  printf "%-9s tabs=%d RSS=%4dMiB main_wakeups/s=%5.1f all_threads/s=%5.1f idle_cpu=%dms/20s\n" $LABEL $N $((RSS/1024)) $(echo "($m1-$m0)/20" | bc -l) $(echo "($a1-$a0)/20" | bc -l) $(( (c1-c0)*10 ))
  kill $PID; wait $PID 2>/dev/null
done
T=""
for i in 1 2 3; do
  rm -f $S/cat_ns
  $BIN --standalone -e sh -c "s=\$(date +%s%N); cat $S/big.log; e=\$(date +%s%N); echo \$((e-s)) > $S/cat_ns" >/dev/null 2>&1 &
  PID=$!
  for j in $(seq 1 240); do [ -s $S/cat_ns ] && break; sleep 0.25; done
  T="$T $(cat $S/cat_ns)"
  kill $PID 2>/dev/null; wait $PID 2>/dev/null
done
python3 -c "
import statistics; t=statistics.median([int(x) for x in '$T'.split()])/1e9
print(f'%-9s cat 150MiB median of 3: {t:.2f}s = {150/t:.1f} MiB/s  (runs: $T ns)' % '$LABEL')"
