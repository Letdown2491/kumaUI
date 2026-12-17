#!/usr/bin/env python3
"""Decides whether a memory probe run leaked.

    memory-probe-judge.py SAMPLES ROUNDS PART...
    memory-probe-judge.py --self-test

SAMPLES has a line for each sample: part, round, memory in KB, and open
files, with tabs between them. A round's value is the median of its
samples.

The first round fills the caches, so growth is counted from the second.
Both limits are growth per round. On 2026-12-13, 21 runs of a good
build grew by 0.39 MB a round at most, with and without a GPU and with all
five parts at once. A build that lost 40 KB a notification grew by 1.44.

Memory fails when the last round alone grew more than the limit, or when
the average did and the last round still grew more than half of it. A
leak grows about the same each round, so it fails either way. A shell
that settles grows less each round: on 2026-12-16, 20 popups runs grew
by 0.95, 0.58 and 0.20 MB from round to round. Once, on 0.19.0, one
round jumped 1.9 MB and the next grew 0.1; that is an allocation that
happened once, not a leak, and passes (#224).
"""
import statistics
import sys

MEMORY_KB = 1024
FILES = 1


def judge(lines, rounds, parts):
    """The table to print, and what is wrong."""
    samples = {}
    for line in lines:
        part, number, memory, files = line.split("\t")
        samples.setdefault((part, int(number)), []).append((int(memory), int(files)))
    table, wrong = [], []
    for part in parts:
        found = [samples.get((part, number), []) for number in range(1, rounds + 1)]
        if rounds < 3 or any(len(each) < 3 for each in found):
            wrong.append(f"{part}: measurements are missing")
            continue
        memory = [statistics.median(sample[0] for sample in each) for each in found]
        files = [statistics.median(sample[1] for sample in each) for each in found]
        grew = (memory[-1] - memory[1]) / (rounds - 2)
        opened = (files[-1] - files[1]) / (rounds - 2)
        table.append(
            f"{part:<11} memory MB: {' '.join(f'{kb / 1024:.1f}' for kb in memory)}"
            f"  ({grew / 1024:+.2f} a round)"
            f"  files: {' '.join(f'{count:.0f}' for count in files)}"
        )
        last = memory[-1] - memory[-2]
        if last > MEMORY_KB:
            wrong.append(f"{part}: memory grew {last / 1024:.2f} MB in the last round, over {MEMORY_KB / 1024:.2f}")
        elif grew > MEMORY_KB and last > MEMORY_KB / 2:
            wrong.append(f"{part}: memory grew {grew / 1024:.2f} MB a round, over {MEMORY_KB / 1024:.2f}")
        if opened > FILES:
            wrong.append(f"{part}: {opened:.1f} more files stayed open each round, over {FILES}")
    return table, wrong


def self_test():
    def run(memory, files=(30, 30, 30, 30), skip=None):
        lines = [
            f"p\t{n}\t{kb + extra}\t{count}"
            for n, (kb, count) in enumerate(zip(memory, files), 1)
            if n != skip
            for extra in (0, 0, 90000)
        ]
        return judge(lines, 4, ["p"])[1]

    steady = (100000, 160000, 160500, 160200)
    assert not run(steady), "a cache that fills once is not a leak"
    assert run((100000, 110000, 120000, 130000)), "steady growth is"
    assert run((100000, 160000, 161400, 162300)), "so is a leak that wavers"
    assert run((100000, 160000, 160200, 161300)), "so is a last round over the limit"
    assert not run((100000, 160000, 162000, 162100)), "a jump that happens once is not"
    assert not run((100000, 161000, 161600, 161800)), "nor is a shell that settles"
    assert run(steady, files=(30, 32, 34, 36)), "so are files that stay open"
    assert run(steady, skip=3), "a missing round must fail"
    assert judge([], 4, ["p"])[1], "so must an empty run"
    print("memory-probe-judge: self-test passed")


if sys.argv[1:] == ["--self-test"]:
    self_test()
else:
    with open(sys.argv[1]) as samples:
        table, wrong = judge(samples.read().splitlines(), int(sys.argv[2]), sys.argv[3:])
    print("\n".join(table))
    for each in wrong:
        print(f"FAIL: {each}")
    if wrong:
        sys.exit(1)
    print("PASS")
