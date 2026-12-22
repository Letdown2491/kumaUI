#!/usr/bin/env python3
"""Checks the docs for broken links, missing files, and em dashes.

    ./scripts/check-docs.py

It looks at Markdown files that git tracks. Links to other sites are not
checked. The changelog's older entries may name files that have since
moved, so only its links are checked. Links to a heading (#anchor) in
another Markdown file must name a heading it has.

Em dashes are also refused in code and its comments (Rust, shell and
Python files) and in the lines our gpui patches add.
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


def anchors(path, cache={}):
    """The #anchors GitHub makes for a Markdown file's headings."""
    if path not in cache:
        found = set()
        counts = {}
        for line in path.read_text().splitlines():
            match = re.match(r"#{1,6}\s+(.*)", line)
            if not match:
                continue
            text = re.sub(r"[`*_\[\]()]", "", match.group(1)).strip().lower()
            slug = re.sub(r"[^\w\- ]", "", text).replace(" ", "-")
            n = counts.get(slug, 0)
            counts[slug] = n + 1
            found.add(slug if n == 0 else f"{slug}-{n}")
        cache[path] = found
    return cache[path]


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
                target, _, anchor = target.partition("#")
                if re.match(r"[a-z]+:", target):
                    continue
                if not target:
                    target = Path(name).name
                    if not anchor:
                        continue
                try:
                    full = (path.parent / target).resolve().relative_to(ROOT)
                except ValueError:
                    problems.append(f"{where}: link leaves the repo: {target}")
                    continue
                if str(full) not in known:
                    problems.append(f"{where}: broken link: {target}")
                elif anchor and str(full).endswith(".md") and anchor not in anchors(ROOT / full):
                    problems.append(f"{where}: no heading #{anchor} in {target}")
            # research notes also cite other projects' docs
            if name == "CHANGELOG.md" or name.startswith("docs/research/"):
                continue
            for target in DOC_PATH.findall(line):
                if target not in known:
                    problems.append(f"{where}: no such file: {target}")

    # code, scripts and the lines our patches add speak the same way
    for name in tracked("*.rs", "*.sh", "*.py", "*.patch"):
        if name.startswith("vendor/"):
            continue
        patch = name.endswith(".patch")
        for number, line in enumerate((ROOT / name).read_text().splitlines(), 1):
            if patch and not (line.startswith("+") and not line.startswith("+++")):
                continue
            if EM_DASH in line:
                problems.append(f"{name}:{number}: em dash")

    for problem in problems:
        print(problem)
    print(f"check-docs: {len(problems)} problem(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
