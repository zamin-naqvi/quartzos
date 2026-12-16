#!/usr/bin/env python3
"""Stdlib-only PNG inspector for headless screenshot checks.

  pngtool.py grid  FILE [x0 y0 x1 y1]   coarse RGB grid of a region
  pngtool.py ascii FILE x0 y0 x1 y1     darkness map (text/glyph check)
"""
import struct
import sys
import zlib


def load(path):
    d = open(path, "rb").read()
    assert d[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, w, h, ct, idat = 8, 0, 0, 0, bytearray()
    while pos < len(d):
        ln = struct.unpack(">I", d[pos:pos + 4])[0]
        typ, chunk = d[pos + 4:pos + 8], d[pos + 8:pos + 8 + ln]
        if typ == b"IHDR":
            w, h, _bd, ct = struct.unpack(">IIBB", chunk[:10])
        elif typ == b"IDAT":
            idat += chunk
        elif typ == b"IEND":
            break
        pos += 12 + ln
    raw = zlib.decompress(bytes(idat))
    ch = {0: 1, 2: 3, 4: 2, 6: 4}[ct]
    stride = w * ch
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        f = raw[p]
        p += 1
        line = bytearray(raw[p:p + stride])
        p += stride
        for i in range(stride):
            a = line[i - ch] if i >= ch else 0
            b = prev[i]
            c = prev[i - ch] if i >= ch else 0
            x = line[i]
            if f == 1:
                x += a
            elif f == 2:
                x += b
            elif f == 3:
                x += (a + b) >> 1
            elif f == 4:
                pp = a + b - c
                pa, pb, pc = abs(pp - a), abs(pp - b), abs(pp - c)
                x += a if pa <= pb and pa <= pc else (b if pb <= pc else c)
            line[i] = x & 255
        out[y * stride:(y + 1) * stride] = line
        prev = line
    return w, h, ch, out


def main():
    mode, path = sys.argv[1], sys.argv[2]
    w, h, ch, px = load(path)

    def at(x, y):
        i = (y * w + x) * ch
        return px[i], px[i + 1], px[i + 2]

    x0, y0, x1, y1 = [int(v) for v in sys.argv[3:7]] if len(sys.argv) >= 7 else (0, 0, w, h)
    if mode == "grid":
        cols, rows = 12, 10
        print(f"{w}x{h} region ({x0},{y0})-({x1},{y1})")
        for r in range(rows):
            y = min(h - 1, y0 + int((r + 0.5) * (y1 - y0) / rows))
            cells = []
            for c in range(cols):
                x = min(w - 1, x0 + int((c + 0.5) * (x1 - x0) / cols))
                cells.append("%3d,%3d,%3d" % at(x, y))
            print(f"y{y:4d}: " + " | ".join(cells))
    elif mode == "ascii":
        ramp = " .:-=+*#%@"
        sx = max(1, (x1 - x0) // 120)
        sy = max(1, (y1 - y0) // 40)
        for y in range(y0, y1, sy):
            row = ""
            for x in range(x0, x1, sx):
                r, g, b = at(x, y)
                lum = (r + g + b) // 3
                row += ramp[int(lum / 255 * (len(ramp) - 1))]  # bright = dense
            print(row)


if __name__ == "__main__":
    main()
