#!/usr/bin/env python3
"""Checks the docs for broken links, missing files, and em dashes.

    ./scripts/check-docs.py

It looks at Markdown files that git tracks. Links to other sites are not
checked. The changelog's older entries may name files that have since
moved, so only its links are checked.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EM_DASH = chr(0x2014)

LINK = re.compile(r"\]\(([^)\s]+)\)")
DOC_PATH = re.compile(r"(?<![\w/~.-])(docs/[\w./-]+\.(?:md|webp))")


def tracked(*patterns):
    out = subprocess.run(
        ["git", "ls-files", "-z", *patterns],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    return [name for name in out.split("\0") if name]


def main():
    everything = set(tracked())
    folders = {str(p) for name in everything for p in Path(name).parents}
    known = everything | folders
    problems = []

    for name in tracked("*.md"):
        if name.startswith("kuma-files/tests/"):
            continue
        path = ROOT / name
        for number, line in enumerate(path.read_text().splitlines(), 1):
            where = f"{name}:{number}"
            if EM_DASH in line:
                problems.append(f"{where}: em dash")
            for target in LINK.findall(line):
                target = target.split("#")[0]
                if not target or re.match(r"[a-z]+:", target):
                    continue
                try:
                    full = (path.parent / target).resolve().relative_to(ROOT)
                except ValueError:
                    problems.append(f"{where}: link leaves the repo: {target}")
                    continue
                if str(full) not in known:
                    problems.append(f"{where}: broken link: {target}")
            # research notes also cite other projects' docs
            if name == "CHANGELOG.md" or name.startswith("docs/research/"):
                continue
            for target in DOC_PATH.findall(line):
                if target not in known:
                    problems.append(f"{where}: no such file: {target}")

    for problem in problems:
        print(problem)
    print(f"check-docs: {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
