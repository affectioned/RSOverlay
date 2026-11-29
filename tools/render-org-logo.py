"""Render docs/brand/rsvr-apps-logo-1024.png (the rsvr-apps org avatar) with Pillow,
4x supersampled: python tools/render-org-logo.py docs/brand/rsvr-apps-logo-1024.png
Keep it in step with docs/brand/rsvr-apps-logo.svg (rounded rects only)."""
import sys
from PIL import Image, ImageDraw

S = 4
N = 1024 * S
BG, EDGE, ROSE = (0x0B, 0x0B, 0x0D), (0x2A, 0x2A, 0x2F), (0xE8, 0x8F, 0xA2)


def mix(a, alpha):
    return tuple(round(BG[i] * (1 - alpha) + a[i] * alpha) for i in range(3))


img = Image.new('RGBA', (N, N), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle((8 * S, 8 * S, 1016 * S, 1016 * S), 232 * S, fill=BG)
d.rounded_rectangle((8 * S, 8 * S, 1016 * S, 1016 * S), 232 * S, outline=EDGE, width=3 * S)
# x, y, w, h, stroke opacity, filled
for x, y, a, filled in [(208, 232, 0.22, False), (322, 367, 0.5, True), (436, 502, 1.0, True)]:
    w, h, r, sw = 380, 290, 56, 40
    box = ((x - sw / 2) * S, (y - sw / 2) * S, (x + w + sw / 2) * S, (y + h + sw / 2) * S)
    d.rounded_rectangle(box, (r + sw / 2) * S, fill=mix(ROSE, a))
    inner = ((x + sw / 2) * S, (y + sw / 2) * S, (x + w - sw / 2) * S, (y + h - sw / 2) * S)
    d.rounded_rectangle(inner, (r - sw / 2) * S, fill=BG)
img = img.resize((1024, 1024), Image.LANCZOS)
img.save(sys.argv[1], optimize=True)
img.resize((256, 256), Image.LANCZOS).save(sys.argv[1].replace('.png', '-256.png'), optimize=True)
print('ok')
