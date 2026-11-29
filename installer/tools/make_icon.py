# Generates app/icon.ico (16/32/48/256) for Muzik.
# Usage: python installer/tools/make_icon.py
from pathlib import Path
from PIL import Image, ImageDraw

S = 1024  # supersampled canvas
BG = (0x26, 0x25, 0x2B, 255)
ACCENT = (0xE0, 0xA0, 0x40, 255)
WHITE = (255, 255, 255, 255)


def render() -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    pad = 32
    d.rounded_rectangle((pad, pad, S - pad, S - pad), radius=220, fill=BG)
    c, r = S / 2, 330
    d.ellipse((c - r, c - r, c + r, c + r), fill=ACCENT)
    # Beamed eighth-note pair
    hr_x, hr_y = 78, 60  # note head radii
    stem_w = 34
    h1 = (c - 118, c + 140)
    h2 = (c + 132, c + 100)
    top1 = c - 150
    top2 = c - 190
    for (hx, hy), top in ((h1, top1), (h2, top2)):
        d.ellipse((hx - hr_x, hy - hr_y, hx + hr_x, hy + hr_y), fill=WHITE)
        sx = hx + hr_x - stem_w
        d.rectangle((sx, top, sx + stem_w, hy - 8), fill=WHITE)
    # beam (slanted quad)
    x1 = h1[0] + hr_x - stem_w
    x2 = h2[0] + hr_x
    bh = 70
    d.polygon([(x1, top1), (x2, top2), (x2, top2 + bh), (x1, top1 + bh)], fill=WHITE)
    return img


def main() -> None:
    out = Path(__file__).resolve().parents[2] / "app" / "icon.ico"
    big = render()
    sizes = [(256, 256), (48, 48), (32, 32), (16, 16)]
    imgs = [big.resize(s, Image.LANCZOS) for s in sizes]
    imgs[0].save(out, format="ICO", sizes=sizes, append_images=imgs[1:])
    print(out, out.stat().st_size)


if __name__ == "__main__":
    main()
