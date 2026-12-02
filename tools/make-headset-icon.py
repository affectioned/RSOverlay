"""Make the Steam Frame build's dashboard icon: the app icon with a
headset badge in the corner, so the copy running on the headset can be
told apart from the PC's at a glance in the SteamVR dashboard.

    python tools/make-headset-icon.py <icon.png> <out.png>
"""
import sys
from PIL import Image, ImageDraw

S = 4  # supersampling


def badge(size):
    """White disc with dark VR goggles, `size` px, drawn at S x."""
    n = size * S
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    # Disc with a dark rim so it separates from the icon behind it.
    d.ellipse((0, 0, n - 1, n - 1), fill=(12, 12, 14, 255))
    rim = int(n * 0.07)
    d.ellipse((rim, rim, n - 1 - rim, n - 1 - rim), fill=(245, 245, 247, 255))
    # Goggles: a rounded body with a nose notch and two lenses.
    ink = (12, 12, 14, 255)
    w, h = n * 0.60, n * 0.32
    x0, y0 = (n - w) / 2, (n - h) / 2 + n * 0.02
    d.rounded_rectangle((x0, y0, x0 + w, y0 + h), radius=h * 0.38, fill=ink)
    # Lenses.
    lw, lh = w * 0.32, h * 0.50
    for cx in (n / 2 - w * 0.21, n / 2 + w * 0.21):
        d.rounded_rectangle((cx - lw / 2, y0 + (h - lh) / 2, cx + lw / 2, y0 + (h + lh) / 2), radius=lh * 0.45, fill=(245, 245, 247, 255))
    # Strap stubs.
    sh = h * 0.30
    d.rectangle((x0 - n * 0.06, y0 + h / 2 - sh / 2, x0 + 2, y0 + h / 2 + sh / 2), fill=ink)
    d.rectangle((x0 + w - 2, y0 + h / 2 - sh / 2, x0 + w + n * 0.06, y0 + h / 2 + sh / 2), fill=ink)
    return im.resize((size, size), Image.LANCZOS)


def main(src, out):
    icon = Image.open(src).convert("RGBA")
    W = icon.width
    b = badge(int(W * 0.40))
    pos = (W - b.width, W - b.height)
    icon.alpha_composite(b, pos)
    icon.save(out, optimize=True)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
