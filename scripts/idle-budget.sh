#!/usr/bin/env bash
# Idle-budget guard: what the running kuma-shell costs while nobody uses
# it, in CPU and in commands started. Read-only.
#
#   ./scripts/idle-budget.sh        # 60 seconds
#   ./scripts/idle-budget.sh 120    # longer, up to 240
#
# Let the shell run for a minute first, then leave panels, volume, and
# media alone: all of them cost CPU, and none of it is idle cost. The
# bar's widgets count, so compare runs with the same bar.
#
# CPU is the shell plus the commands it has waited for, as a share of
# one core. Over the goal prints a note; over the budget fails, and the
# gap between them is there because runs differ.
#
# Commands are the shell's direct children, sampled every 10ms: very
# short ones can be missed, so the count is a floor. A command run
# under `timeout` is one direct child, not two.
#
# CPU_GOAL, CPU_BUDGET (percent of a core) and COMMANDS_BUDGET (per
# minute) override the defaults. Exits 1 on a breach, 2 when there was
# nothing valid to measure.
set -euo pipefail

secs=${1:-60}
if ! [[ "$secs" =~ ^[0-9]+$ ]] || ((secs < 10 || secs > 240)); then
    echo "idle-budget: the window must be 10 to 240 seconds" >&2
    exit 2
fi

pid=$(systemctl --user show -p MainPID --value kuma-shell 2>/dev/null || true)
if [[ -z "$pid" || "$pid" == 0 ]]; then
    echo "idle-budget: kuma-shell.service is not running" >&2
    exit 2
fi

echo "idle-budget: measuring pid $pid for ${secs}s, leave the shell alone"
exec python3 -I - "$pid" "$secs" \
    "${CPU_GOAL:-1.0}" "${CPU_BUDGET:-1.5}" "${COMMANDS_BUDGET:-30}" <<'PY'
import collections
import os
import sys
import time

pid, secs = int(sys.argv[1]), int(sys.argv[2])
goal, budget, commands_budget = map(float, sys.argv[3:6])
hz = os.sysconf("SC_CLK_TCK")


def stat():
    """The shell's own ticks, its waited-for children's, and its start."""
    with open(f"/proc/{pid}/stat") as f:
        # the name is in parentheses and can hold spaces
        fields = f.read().rsplit(")", 1)[1].split()
    return (
        int(fields[11]) + int(fields[12]),
        int(fields[13]) + int(fields[14]),
        fields[19],
    )


def sample(seen):
    for tid in os.listdir(f"/proc/{pid}/task"):
        try:
            with open(f"/proc/{pid}/task/{tid}/children") as f:
                kids = f.read().split()
        except OSError:
            continue
        for kid in kids:
            seen.setdefault(kid, "(gone before it could be read)")
            try:
                with open(f"/proc/{kid}/cmdline") as f:
                    args = f.read().replace("\0", " ").strip()
            except OSError:
                continue
            # the last reading wins: a fork shows the shell's own first
            if args:
                seen[kid] = args


try:
    before = stat()
    already, seen = {}, {}
    sample(already)
    start = time.monotonic()
    while time.monotonic() - start < secs:
        sample(seen)
        time.sleep(0.01)
    span = time.monotonic() - start
    after = stat()
except OSError:
    print("idle-budget: the shell stopped during the window", file=sys.stderr)
    sys.exit(2)
if before[2] != after[2]:
    print("idle-budget: the shell restarted during the window", file=sys.stderr)
    sys.exit(2)

own, kids = ((b - a) * 100 / hz / span for a, b in zip(before[:2], after[:2]))
total = own + kids
started = [args for kid, args in seen.items() if kid not in already]
rate = len(started) * 60 / span

failed = False


def verdict(over, text):
    global failed
    failed = failed or over
    print(f"idle-budget: {'BREACH' if over else 'ok'} {text}")


verdict(
    total > budget,
    f"CPU {total:.2f}% of a core (shell {own:.2f}%, commands {kids:.2f}%, budget {budget:g}%)",
)
if goal < total <= budget:
    print(f"idle-budget: note: over the {goal:g}% goal")
verdict(
    rate > commands_budget,
    f"at least {rate:.0f} commands a minute (budget {commands_budget:g})",
)
for args, count in collections.Counter(started).most_common(8):
    print(f"  {count:>3}  {args[:70]}")
sys.exit(1 if failed else 0)
PY
