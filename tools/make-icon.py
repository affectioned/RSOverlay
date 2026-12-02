"""RSOverlay's mark: two solid windows, one floating in front of the other.
Solid shapes in the style of SteamVR's own dashboard icons (our own
drawing). Writes every logo file from one set of measurements:

    python tools/make-icon.py

- docs/brand/rsoverlay-logo.svg       tile, 1024
- docs/brand/rsoverlay-logo-1024.png
- crates/rsoverlay-app/steamvr/icon.png   tile, 256 (SteamVR app lists)
- crates/rsoverlay-ui/src/icons/brand.svg     white mark, tinted at runtime
Then run make-headset-icon.py for the Steam Frame build's icon.
"""
import os
from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PINK, BG, EDGE = "#E88FA2", "#0B0B0D", "#2A2A2F"
DIM_OPACITY = 0.47

BACK = (0.20, 0.22, 0.70, 0.58)      # back window
FRONT = (0.32, 0.36, 0.80, 0.72)     # front window
GAP = (0.29, 0.33, 0.83, 0.75)       # dark gap around the front window
R_WIN, R_GAP = 0.06, 0.075
BAR, BAR_H = 0.07, 0.022             # title bar: cut line below the top


def bar(box):
    x0, y0, x1, _ = box
    return (x0, y0 + BAR, x1, y0 + BAR + BAR_H)


def hexrgba(h, a=1.0):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4)) + (round(255 * a),)


def png(size):
    S = 8
    n = size * S
    X = lambda v: v * n
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((X(8 / 1024), X(8 / 1024), X(1016 / 1024), X(1016 / 1024)), radius=X(232 / 1024), fill=hexrgba(BG), outline=hexrgba(EDGE), width=max(1, int(X(3 / 1024))))
    # back window (dimmed pink blended over the dark tile)
    back = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    b = ImageDraw.Draw(back)
    b.rounded_rectangle([X(v) for v in BACK], radius=X(R_WIN), fill=hexrgba(PINK))
    b.rectangle([X(v) for v in bar(BACK)], fill=(0, 0, 0, 0))
    b.rounded_rectangle([X(v) for v in GAP], radius=X(R_GAP), fill=(0, 0, 0, 0))
    a = back.split()[3].point(lambda v: int(v * DIM_OPACITY))
    back.putalpha(a)
    im.alpha_composite(back)
    d = ImageDraw.Draw(im)
    d.rounded_rectangle([X(v) for v in FRONT], radius=X(R_WIN), fill=hexrgba(PINK))
    d.rectangle([X(v) for v in bar(FRONT)], fill=hexrgba(BG))
    return im.resize((size, size), Image.LANCZOS)


def svg(scale, tile=True, color=PINK):
    s = lambda v: f"{v * scale:.1f}"
    def rrect(box, r, fill, extra=""):
        x0, y0, x1, y1 = box
        return f'<rect x="{s(x0)}" y="{s(y0)}" width="{s(x1 - x0)}" height="{s(y1 - y0)}" rx="{s(r)}" fill="{fill}"{extra}/>'
    def rect(box, fill):
        x0, y0, x1, y1 = box
        return f'<rect x="{s(x0)}" y="{s(y0)}" width="{s(x1 - x0)}" height="{s(y1 - y0)}" fill="{fill}"/>'
    view = f"0 0 {s(1)} {s(1)}" if tile else f"{s(0.14)} {s(0.16)} {s(0.72)} {s(0.72)}"
    p = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}">']
    if tile:
        p.append(f'<rect x="{s(8/1024)}" y="{s(8/1024)}" width="{s(1008/1024)}" height="{s(1008/1024)}" rx="{s(232/1024)}" fill="{BG}"/>')
        p.append(f'<rect x="{s(9.5/1024)}" y="{s(9.5/1024)}" width="{s(1005/1024)}" height="{s(1005/1024)}" rx="{s(230.5/1024)}" fill="none" stroke="{EDGE}" stroke-width="{s(3/1024)}"/>')
    # Cuts are masks, so the mark works on any background.
    p.append(f'<mask id="back" maskUnits="userSpaceOnUse" x="0" y="0" width="{s(1)}" height="{s(1)}"><rect width="{s(1)}" height="{s(1)}" fill="#fff"/>' + rect(bar(BACK), "#000") + rrect(GAP, R_GAP, "#000") + "</mask>")
    p.append(f'<mask id="front" maskUnits="userSpaceOnUse" x="0" y="0" width="{s(1)}" height="{s(1)}"><rect width="{s(1)}" height="{s(1)}" fill="#fff"/>' + rect(bar(FRONT), "#000") + "</mask>")
    p.append(rrect(BACK, R_WIN, color, f' fill-opacity="{DIM_OPACITY}" mask="url(#back)"'))
    p.append(rrect(FRONT, R_WIN, color, ' mask="url(#front)"'))
    return "\n  ".join(p) + "\n</svg>\n"


def main():
    p = lambda *a: os.path.join(ROOT, *a)
    with open(p("docs", "brand", "rsoverlay-logo.svg"), "w", encoding="utf-8", newline="\n") as f:
        f.write(svg(1024))
    with open(p("crates", "rsoverlay-ui", "src", "icons", "brand.svg"), "w", encoding="utf-8", newline="\n") as f:
        f.write("<!-- RSOverlay mark: two windows, one floating in front of the other. White; tinted at runtime. Made by tools/make-icon.py. -->\n" + svg(48, tile=False, color="#FFFFFF"))
    png(1024).save(p("docs", "brand", "rsoverlay-logo-1024.png"), optimize=True)
    png(256).save(p("crates", "rsoverlay-app", "steamvr", "icon.png"), optimize=True)
    print("wrote the logo files")


if __name__ == "__main__":
    main()
