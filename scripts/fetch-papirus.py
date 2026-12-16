#!/usr/bin/env python3
"""Fetch Papirus app icons (SVG) into assets/icons/, following git symlinks.

Papirus stores many icons as symlinks; raw.githubusercontent returns the link
target as text, so we resolve it manually.

  python scripts/fetch-papirus.py notes=accessories-text-editor,gedit [name=cand1,cand2 ...]
"""
import os
import posixpath
import subprocess
import sys

REPO = "PapirusDevelopmentTeam/papirus-icon-theme"
BASE = "Papirus/64x64/apps"
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "icons")


def raw(path):
    url = f"https://raw.githubusercontent.com/{REPO}/master/{path}"
    return subprocess.run(["curl", "-sSL", "--retry", "3", url], capture_output=True).stdout


def resolve(path, depth=0):
    if depth > 6:
        return None
    data = raw(path)
    if not data:
        return None
    if b"<svg" in data[:800] or b"<?xml" in data[:800]:
        return data
    tgt = data.decode("utf-8", "ignore").strip()
    if not tgt or len(tgt) > 256 or "\n" in tgt or tgt.startswith("404"):
        return None
    return resolve(posixpath.normpath(posixpath.join(posixpath.dirname(path), tgt)), depth + 1)


def main():
    os.makedirs(OUT, exist_ok=True)
    ok = True
    for spec in sys.argv[1:]:
        name, cands = spec.split("=", 1)
        for c in cands.split(","):
            data = resolve(f"{BASE}/{c}.svg")
            if data:
                with open(os.path.join(OUT, f"{name}.svg"), "wb") as f:
                    f.write(data)
                print(f"{name:10s} <- {c}.svg ({len(data)} bytes)")
                break
        else:
            print(f"{name:10s} !! none of {cands}")
            ok = False
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
