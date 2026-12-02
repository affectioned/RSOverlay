"""Make the Steam Frame build's icon: the app icon with a Steam Frame
badge in the corner, so the copy running on the headset can be told apart
from the PC's at a glance in SteamVR. The badge is our own drawing of the
Frame's visor shape (wide body, nose arch, inner outline).

    python tools/make-headset-icon.py <icon.png> <out.png>
"""
import sys
from PIL import Image, ImageChops, ImageDraw

S = 8  # supersampling
BG = (11, 11, 13, 255)
FG = (245, 245, 247, 255)


def frame_mask(n, inset=0.0):
    """The Steam Frame's visor, seen from the front."""
    m = Image.new("L", (n, n), 0)
    d = ImageDraw.Draw(m)
    i = inset * n
    d.rounded_rectangle((0.06 * n + i, 0.24 * n + i, 0.94 * n - i, 0.76 * n - i), radius=0.20 * n - i * 0.6, fill=255)
    nw, nh = 0.30 * n + 2 * i, 0.34 * n + 2 * i  # nose arch
    cx, cy = 0.5 * n, 0.80 * n
    d.ellipse((cx - nw / 2, cy - nh / 2, cx + nw / 2, cy + nh / 2), fill=0)
    return m


def frame_badge(size):
    n = size * S
    outer, ring = frame_mask(n), ImageChops.subtract(frame_mask(n, 0.05), frame_mask(n, 0.075))
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    im.paste(Image.new("RGBA", (n, n), FG), (0, 0), outer)
    im.paste(Image.new("RGBA", (n, n), BG), (0, 0), ring)
    return im.resize((size, size), Image.LANCZOS)


def main(src, out):
    icon = Image.open(src).convert("RGBA")
    W = icon.width
    bs = int(W * 0.37)
    # Dark backing so the logo underneath doesn't run into the badge,
    # clipped to the icon's own rounded tile.
    n = W * S
    back = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    x0, y0 = n - bs * S - 0.03 * n, n - bs * S * 0.78 - 0.03 * n
    ImageDraw.Draw(back).rounded_rectangle((x0 - 0.06 * n, y0 - 0.06 * n, n, n), radius=0.14 * n, fill=BG)
    back = back.resize((W, W), Image.LANCZOS)
    back.putalpha(ImageChops.multiply(back.split()[3], icon.split()[3]))
    icon.alpha_composite(back)
    icon.alpha_composite(frame_badge(bs), (W - bs - int(W * 0.04), W - bs))
    icon.save(out, optimize=True)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
