from fontTools.ttLib import TTFont
import sys
want = sys.argv[1].split(",")
for path in ["assets/fonts/Phosphor.ttf", "assets/fonts/Phosphor-Fill.ttf"]:
    f = TTFont(path)
    cmap = f.getBestCmap()
    inv = {}
    for cp, name in cmap.items():
        inv.setdefault(name, cp)
    print(path)
    for w in want:
        hits = [(n, hex(cp)) for n, cp in inv.items() if n == w or n == w + "-fill"]
        print("  ", w, hits)
