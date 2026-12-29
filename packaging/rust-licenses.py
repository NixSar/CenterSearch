"""Writes the licence texts of every Rust library in CenterSearch's programs
into one file: python packaging/rust-licenses.py <file>"""

import json
import pathlib
import subprocess
import sys

PROGRAMS = ["service", "ui-tray", "pictures", "ai-ocr", "documents"]
TEXTS = ("license", "licence", "copying", "notice", "unlicense", "copyright")


def libraries():
    host = next(
        line.split()[1]
        for line in subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
        if line.startswith("host:")
    )
    data = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", host]
        )
    )
    packages = {p["id"]: p for p in data["packages"]}
    needs = {n["id"]: n["deps"] for n in data["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] in PROGRAMS and p["source"] is None]
    seen = set(todo)
    while todo:
        for dep in needs[todo.pop()]:
            # A library only needed for tests or while building is in no
            # program.
            if any(k["kind"] is None for k in dep["dep_kinds"]) and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    found = [packages[i] for i in seen if packages[i]["source"]]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def main():
    bar = "=" * 72
    parts = ["The Rust libraries in CenterSearch, with their licences.\n"]
    without = []
    for p in libraries():
        folder = pathlib.Path(p["manifest_path"]).parent
        texts = [f for f in sorted(folder.iterdir()) if f.is_file() and f.name.lower().startswith(TEXTS)]
        parts.append(f"{bar}\n{p['name']} {p['version']}\n{p['repository'] or ''}\nLicence: {p['license'] or 'see below'}\n")
        for f in texts:
            parts.append(f"--- {f.name}\n{f.read_text(encoding='utf-8', errors='replace').strip()}\n")
        if not texts:
            without.append(p["name"])
    pathlib.Path(sys.argv[1]).write_text("\n".join(parts), encoding="utf-8")
    print(f"{len(parts) - 1} parts; named by licence only: {', '.join(without) or 'none'}")


main()
