"""The rsvr-apps org logo: a VR headset standing in its playspace ring,
solid shapes in the style of the apps' icons (SteamVR's own icon style; our
own drawing). Writes every org logo file from one set of measurements:

    python tools/render-org-logo.py

- docs/brand/rsvr-apps-logo.svg
- docs/brand/rsvr-apps-logo-1024.png   (org avatar; the website copies it)
- docs/brand/rsvr-apps-logo-256.png

Drawing order: the ring's back half (dimmed), a dark gap around the headset,
the headset (nose notch and visor seam cut out), then the ring's front half.
"""
import os
from PIL import Image, ImageDraw

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BRAND = os.path.join(ROOT, "docs", "brand")
PINK, BG, EDGE = "#E88FA2", "#0B0B0D", "#2A2A2F"
DIM = 0.47

# Everything in 0..1 of the tile.
HEAD = (0.5, 0.44, 0.52, 0.28)        # centre x, centre y, width, height
GAP = 0.06                            # dark gap added to width and height
RING = (0.5, 0.60, 0.40, 0.13, 0.034)  # centre x, centre y, radius x, radius y, thickness
SEAM = 0.018                          # visor seam height


def head_parts(cx, cy, w, h):
    """(strap stubs, body) as rounded rects (x0, y0, x1, y1, r); the notch circle; the seam rect."""
    x0, y0, x1, y1 = cx - w / 2, cy - h / 2, cx + w / 2, cy + h / 2
    sh = h * 0.30
    stubs = [(x0 - w * 0.07, cy - sh / 2, x0 + w * 0.05, cy + sh / 2, sh * 0.3),
             (x1 - w * 0.05, cy - sh / 2, x1 + w * 0.07, cy + sh / 2, sh * 0.3)]
    body = (x0, y0, x1, y1, h * 0.34)
    r = h * 0.26
    notch = (cx, y1 + r * 0.15, r)
    seam = (x0 + w * 0.10, y0 + h * 0.30, x1 - w * 0.10, y0 + h * 0.30 + SEAM)
    return stubs, body, notch, seam


def rgba(h, a=1.0):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4)) + (round(255 * a),)


def png(size):
    S = 8
    n = size * S
    X = lambda v: v * n
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((X(8 / 1024), X(8 / 1024), X(1016 / 1024), X(1016 / 1024)), radius=X(232 / 1024), fill=rgba(BG), outline=rgba(EDGE), width=max(1, int(X(3 / 1024))))
    # ring
    cx, cy, rx, ry, t = RING
    ring = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    r = ImageDraw.Draw(ring)
    r.ellipse((X(cx - rx), X(cy - ry), X(cx + rx), X(cy + ry)), fill=rgba(PINK))
    r.ellipse((X(cx - rx + t), X(cy - ry + t), X(cx + rx - t), X(cy + ry - t)), fill=(0, 0, 0, 0))
    back = ring.copy()
    back.putalpha(back.split()[3].point(lambda v: int(v * DIM)))
    im.alpha_composite(back)
    # gap, then the headset
    hx, hy, hw, hh = HEAD
    d = ImageDraw.Draw(im)
    stubs, body, _, _ = head_parts(hx, hy, hw + GAP, hh + GAP)
    for (a, b, c, e, rad) in stubs + [body]:
        d.rounded_rectangle((X(a), X(b), X(c), X(e)), radius=X(rad), fill=rgba(BG))
    head = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    hd = ImageDraw.Draw(head)
    stubs, body, notch, seam = head_parts(hx, hy, hw, hh)
    for (a, b, c, e, rad) in stubs + [body]:
        hd.rounded_rectangle((X(a), X(b), X(c), X(e)), radius=X(rad), fill=rgba(PINK))
    nx, ny, nr = notch
    hd.ellipse((X(nx - nr), X(ny - nr), X(nx + nr), X(ny + nr)), fill=(0, 0, 0, 0))
    hd.rectangle([X(v) for v in seam], fill=(0, 0, 0, 0))
    im.alpha_composite(head)
    # the ring's front half over the headset
    top = int(X(cy))
    im.alpha_composite(ring.crop((0, top, n, n)), (0, top))
    return im.resize((size, size), Image.LANCZOS)


def svg():
    k = 1024
    f = lambda v: f"{v * k:.1f}"
    rr = lambda p, fill, extra="": f'<rect x="{f(p[0])}" y="{f(p[1])}" width="{f(p[2] - p[0])}" height="{f(p[3] - p[1])}" rx="{f(p[4])}" fill="{fill}"{extra}/>'
    cx, cy, rx, ry, t = RING
    ring_path = (f'M{f(cx - rx)} {f(cy)}a{f(rx)} {f(ry)} 0 1 0 {f(2 * rx)} 0a{f(rx)} {f(ry)} 0 1 0 {f(-2 * rx)} 0Z'
                 f'M{f(cx - rx + t)} {f(cy)}a{f(rx - t)} {f(ry - t)} 0 1 0 {f(2 * (rx - t))} 0a{f(rx - t)} {f(ry - t)} 0 1 0 {f(-2 * (rx - t))} 0Z')
    hx, hy, hw, hh = HEAD
    gstubs, gbody, _, _ = head_parts(hx, hy, hw + GAP, hh + GAP)
    stubs, body, notch, seam = head_parts(hx, hy, hw, hh)
    nx, ny, nr = notch
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {k} {k}" width="{k}" height="{k}">',
        "<defs>",
        f'<clipPath id="front"><rect x="0" y="{f(cy)}" width="{k}" height="{f(1 - cy)}"/></clipPath>',
        f'<mask id="cut" maskUnits="userSpaceOnUse" x="0" y="0" width="{k}" height="{k}"><rect width="{k}" height="{k}" fill="#fff"/>'
        f'<circle cx="{f(nx)}" cy="{f(ny)}" r="{f(nr)}" fill="#000"/>'
        f'<rect x="{f(seam[0])}" y="{f(seam[1])}" width="{f(seam[2] - seam[0])}" height="{f(seam[3] - seam[1])}" fill="#000"/></mask>',
        "</defs>",
        f'<rect x="8" y="8" width="1008" height="1008" rx="232" fill="{BG}" stroke="{EDGE}" stroke-width="3"/>',
        f'<path d="{ring_path}" fill="{PINK}" fill-opacity="{DIM}" fill-rule="evenodd"/>',
        *[rr(p, BG) for p in gstubs + [gbody]],
        '<g mask="url(#cut)">', *[rr(p, PINK) for p in stubs + [body]], "</g>",
        f'<path d="{ring_path}" fill="{PINK}" fill-rule="evenodd" clip-path="url(#front)"/>',
        "</svg>",
    ]
    return "\n".join(out) + "\n"


if __name__ == "__main__":
    os.makedirs(BRAND, exist_ok=True)
    with open(os.path.join(BRAND, "rsvr-apps-logo.svg"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(svg())
    png(1024).save(os.path.join(BRAND, "rsvr-apps-logo-1024.png"), optimize=True)
    png(256).save(os.path.join(BRAND, "rsvr-apps-logo-256.png"), optimize=True)
    print("ok")
