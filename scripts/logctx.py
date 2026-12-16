#!/usr/bin/env python3
"""Print lines around the first match of a pattern in a log file.

  python scripts/logctx.py build/vbox-serial.log "FAIL C++" [after=8] [before=0]
"""
import sys

path, pat = sys.argv[1], sys.argv[2]
after = int(sys.argv[3]) if len(sys.argv) > 3 else 8
before = int(sys.argv[4]) if len(sys.argv) > 4 else 0
lines = open(path, encoding="utf-8", errors="replace").read().splitlines()
for i, l in enumerate(lines):
    if pat in l:
        for x in lines[max(0, i - before): i + after + 1]:
            print(x)
        break
else:
    print(f"no match for {pat!r}")
