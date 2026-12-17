"""Draw the QuartzOS mark: a faceted quartz crystal point, as a tintable
alpha mask (assets/quartz-mark.png, 512x512). Facets differ in opacity so
the crystal reads as solid in any single colour.

    python scripts/make_mark.py
"""
from PIL import Image, ImageDraw
import pathlib

S = 512
SS = 4  # supersampling
img = Image.new("L", (S * SS, S * SS), 0)
d = ImageDraw.Draw(img)

def P(pts):
    return [(x * SS, y * SS) for x, y in pts]

# outline: pointed top, hexagonal prism body, shallow point at the base
T = (256, 28)
UL, UR = (120, 168), (392, 168)
LL, LR = (120, 384), (392, 384)
B = (256, 484)
C = (256, 226)  # where the termination facets meet the front edge
gap = 9  # transparent seams between facets

# termination (top face)
d.polygon(P([T, UR, C, UL]), fill=255)
# left prism face
d.polygon(P([UL, C, B, LL]), fill=196)
# right prism face
d.polygon(P([C, UR, LR, B]), fill=138)
# seams: thin transparent cuts along the facet edges
for a, b in [(UL, C), (C, UR), (C, B)]:
    d.line(P([a, b]), fill=0, width=gap * SS)

img = img.resize((S, S), Image.LANCZOS)
out = pathlib.Path(__file__).resolve().parents[1] / "assets" / "quartz-mark.png"
rgba = Image.new("RGBA", (S, S), (0, 0, 0, 0))
rgba.putalpha(img)
rgba.save(out)
print(out)
