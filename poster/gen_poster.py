#!/usr/bin/env python3
"""Generate the 40C3 info-beamer poster for BorrowChecker as SVG.

Usage: python3 gen_poster.py [W H OUT.svg]     (default: 1920 1080 40c3-beamer.svg)

Follows the official 40C3 "Model Citizens" style guide (CC0):
  - headings: Jersey 10 | (sub-)subheadings: Hack Bold underlined | body: Hack Regular
  - key colors: 0 = #75B54B (primary), A = #DFEED5 (neutral), B = #031202 (dark bg)
  - subcolors 1-11 as accents, square boxes, minimal decoration ("less is more")

The layout is designed in a 1920x1080 space and uniformly scaled by
s = min(W/1920, H/1080); the title additionally auto-fits the canvas width,
so wide canvases (e.g. 2048x1024) get maximally large type.

Text is flattened to SVG paths with fontTools so the render is font-independent.
Render e.g.:  rsvg-convert -z 2 -o poster-2x.png 40c3-beamer.svg
             magick poster-2x.png -resize 1920x1080 40c3-beamer.png
"""
import sys
from fontTools.ttLib import TTFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.misc.transform import Transform

W = int(sys.argv[1]) if len(sys.argv) > 1 else 1920
H = int(sys.argv[2]) if len(sys.argv) > 2 else 1080
OUT = sys.argv[3] if len(sys.argv) > 3 else \
    "/home/serafin/Documents/Code/borrow-checker/poster/40c3-beamer.svg"

s = min(W / 1920, H / 1080)      # uniform design scale (height-bound on wide canvases)
M = W * 120 / 1920               # side margin, proportional to width


def Y(y):
    return y * H / 1080          # vertical design coordinate -> canvas


def F(size):
    return size * s              # font size -> canvas


# 40C3 palette (style guide, sRGB IEC61966-2.1)
C = {
    "0": "#75B54B", "A": "#DFEED5", "B": "#031202",
    "1": "#13AEA3", "2": "#999FCD", "3": "#B78FBF", "4": "#EB5D9D",
    "5": "#EB6F83", "6": "#F28931", "7": "#FAB93E", "8": "#7EAE83",
    "9": "#3B5831", "10": "#B69D93", "11": "#584744",
}
FONTS = "/home/serafin/Documents/Code/borrow-checker/poster/build/fonts"


class FW:
    """Font wrapper: measure + flatten text to SVG path data."""

    def __init__(self, path):
        self.f = TTFont(path)
        self.upem = self.f["head"].unitsPerEm
        self.cmap = self.f.getBestCmap()
        self.glyphset = self.f.getGlyphSet()
        self.hmtx = self.f["hmtx"]

    def _glyph(self, ch):
        return self.cmap.get(ord(ch)) or ".notdef"

    def width(self, s_, size, tracking=0.0):
        k = size / self.upem
        w = sum(self.hmtx[self._glyph(ch)][0] for ch in s_) * k
        if s_:
            w += tracking * size * (len(s_) - 1)
        return w

    def path(self, s_, x, y, size, tracking=0.0):
        """Flatten s_ with baseline at (x, y); returns (d, width)."""
        k = size / self.upem
        d_parts = []
        cx = x
        for ch in s_:
            gname = self._glyph(ch)
            pen = SVGPathPen(self.glyphset)
            tpen = TransformPen(pen, Transform(k, 0, 0, -k, cx, y))
            self.glyphset[gname].draw(tpen)
            d = pen.getCommands()
            if d:
                d_parts.append(d)
            cx += self.hmtx[gname][0] * k + tracking * size
        w = cx - x - (tracking * size if s_ else 0)
        return " ".join(d_parts), w


JERSEY = FW(f"{FONTS}/Jersey10-Regular.ttf")
HACK = FW(f"{FONTS}/Hack-Regular.ttf")
HACKB = FW(f"{FONTS}/Hack-Bold.ttf")

parts = []


def text(s_, x, y, fw, size, fill, tracking=0.0, opacity=1.0, anchor="start"):
    """Emit text as a path; anchor start/middle/end adjusts x by measured width."""
    w = fw.width(s_, size, tracking)
    if anchor == "middle":
        x -= w / 2
    elif anchor == "end":
        x -= w
    d, _ = fw.path(s_, x, y, size, tracking)
    op = f' opacity="{opacity}"' if opacity != 1.0 else ""
    if d:
        parts.append(f'<path d="{d}" fill="{fill}"{op}/>')
    return w


def underline(cx, y_base, w, color, size):
    h = max(2.5 * s, size * 0.075)
    parts.append(
        f'<rect x="{cx - w / 2:.1f}" y="{y_base + size * 0.16:.1f}" '
        f'width="{w:.1f}" height="{h:.1f}" fill="{color}"/>'
    )


# ---------- background + frame ----------
fi = 48 * s  # frame inset
parts.append(f'<rect width="{W}" height="{H}" fill="{C["B"]}"/>')
parts.append(
    f'<rect x="{fi:.1f}" y="{fi:.1f}" width="{W - 2 * fi:.1f}" height="{H - 2 * fi:.1f}" '
    f'fill="none" stroke="{C["0"]}" stroke-width="{2.5 * s:.2f}"/>'
)

# ---------- header ----------
y_head = Y(152)
w40 = text("40C3", M, y_head, JERSEY, F(68), C["A"])
sub = "MODEL CITIZENS"
ws = text(sub, M + w40 + 30 * s, y_head - 6 * s, HACKB, F(30), C["0"], tracking=0.05)
underline(M + w40 + 30 * s + ws / 2, y_head - 6 * s, ws, C["0"], F(30))
text("27\u201330 DEC 2026 \u00b7 HAMBURG", W - M, y_head - 10 * s, HACK, F(28), C["A"],
     tracking=0.05, opacity=0.75, anchor="end")

# ---------- palette strip (subcolors 0..11) ----------
sq, gap = 16 * s, 12 * s
total = 12 * sq + 11 * gap
x0 = (W - total) / 2
for i in range(12):
    parts.append(
        f'<rect x="{x0 + i * (sq + gap):.1f}" y="{Y(190):.1f}" width="{sq:.1f}" height="{sq:.1f}" fill="{C[str(i)]}"/>'
    )

# ---------- title (tricolore: A + key color 0), auto-fit to canvas width ----------
t1, t2 = "BORROW", "CHECKER"
per_px = JERSEY.width(t1, 1) + JERSEY.width(t2, 1) + 0.12  # incl. 0.12em gap
tsize = min((W - 2 * M - 40 * s) / per_px, H * 0.30)
tgap = 0.12 * tsize
y_title = Y(480)
w1 = JERSEY.width(t1, tsize)
w2 = JERSEY.width(t2, tsize)
x_mid = W / 2 - (w1 + tgap + w2) / 2
text(t1, x_mid, y_title, JERSEY, tsize, C["A"])
text(t2, x_mid + w1 + tgap, y_title, JERSEY, tsize, C["0"])

# ---------- subheading (Hack Bold, underlined) ----------
sub2 = "NO SERVER NEEDED \u2014 USE ANY GIT SERVER"
y_sub = Y(578)
w2s = text(sub2, W / 2, y_sub, HACKB, F(54), C["A"], anchor="middle")
underline(W / 2, y_sub, w2s, C["0"], F(54))

# ---------- body ----------
body = [
    "Shared flat, group trip, festival crew \u2014 BorrowChecker keeps the ledger:",
    "expenses, equal splits, balances, settlements. No accounts \u2014 just a git remote.",
]
y_body = Y(664)
for line in body:
    text(line, W / 2, y_body, HACK, F(33), C["A"], opacity=0.88, anchor="middle")
    y_body += 48 * s

# ---------- feature boxes ----------
boxes = [
    ("7", "FREE", ["no account \u00b7 no fee", "no ads \u00b7 no tracking"]),
    ("4", "OPEN SOURCE", ["read it \u00b7 fork it", "hack it on GitHub"]),
    ("1", "ANY GIT SERVER", ["you host nothing \u2014", "sync via git-over-SSH"]),
    ("2", "F-DROID + FLATPAK", ["soon on Android", "& Linux desktop"]),
]
bx_y, bx_h, bgap = Y(768), 196 * s, 36 * s
bw = (W - 2 * M - 3 * bgap) / 4
for i, (acc, btitle, blines) in enumerate(boxes):
    x = M + i * (bw + bgap)
    ac = C[acc]
    parts.append(
        f'<rect x="{x:.1f}" y="{bx_y:.1f}" width="{bw:.1f}" height="{bx_h:.1f}" '
        f'fill="{ac}" fill-opacity="0.07" stroke="{ac}" stroke-width="{3 * s:.2f}"/>'
    )
    cx = x + bw / 2
    tb = F(33) if HACKB.width(btitle, F(33)) <= bw - 48 * s else F(28)
    wt = text(btitle, cx, bx_y + 66 * s, HACKB, tb, ac, anchor="middle")
    underline(cx, bx_y + 66 * s, wt, ac, tb)
    yy = bx_y + 126 * s
    for bl in blines:
        text(bl, cx, yy, HACK, F(26), C["A"], opacity=0.85, anchor="middle")
        yy += 40 * s

# ---------- footer ----------
y_foot = Y(1012)
text("github.com/araex/borrow-checker", M, y_foot, HACKB, F(30), C["0"])
text("RUST \u00b7 SLINT \u00b7 CRUX CORE", W - M, y_foot - 2 * s, HACK, F(26), C["A"],
     tracking=0.05, opacity=0.7, anchor="end")

svg = (
    f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}">\n'
    + "\n".join(parts)
    + "\n</svg>\n"
)
with open(OUT, "w") as f:
    f.write(svg)
print(f"wrote {OUT} ({W}x{H}, scale {s:.3f}, title {tsize:.0f}px, "
      f"title width {JERSEY.width(t1, tsize) + JERSEY.width(t2, tsize) + tgap:.0f}px)")
