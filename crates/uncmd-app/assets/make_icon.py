"""Draws the uncmd icon: two file panels side by side, the left one with a
highlighted (cursor) row. Writes uncmd.ico (all Windows sizes) and uncmd.png
(256 px, the window icon) next to this script.

Run with Pillow installed:  python make_icon.py
"""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
S = 1024  # drawn large, scaled down smoothly

BG = (31, 41, 55, 255)        # slate
PANE = (232, 238, 245, 255)   # light panel
HEADER = (59, 130, 246, 255)  # blue title bar
LINE = (148, 163, 184, 255)   # file rows
CURSOR = (59, 130, 246, 255)  # selected row
CURSOR_TEXT = (232, 238, 245, 255)


def draw(size: int) -> Image.Image:
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle([24, 24, S - 24, S - 24], radius=190, fill=BG)
    small = size <= 24  # fewer details that would turn to mush
    gap, top, bottom = 56, 150, S - 150
    width = (S - 2 * 130 - gap) // 2
    for i in range(2):
        x0 = 130 + i * (width + gap)
        x1 = x0 + width
        d.rounded_rectangle([x0, top, x1, bottom], radius=48, fill=PANE)
        d.rounded_rectangle([x0, top, x1, top + 120], radius=48, fill=HEADER)
        d.rectangle([x0, top + 70, x1, top + 120], fill=HEADER)
        rows = 3 if small else 5
        step = (bottom - top - 200) // rows
        for r in range(rows):
            y = top + 190 + r * step
            h = 64 if small else 44
            if i == 0 and r == 1:
                d.rounded_rectangle([x0 + 22, y - 18, x1 - 22, y + h + 18], radius=20, fill=CURSOR)
                d.rounded_rectangle([x0 + 60, y, x1 - 90, y + h], radius=h // 2, fill=CURSOR_TEXT)
            else:
                d.rounded_rectangle([x0 + 60, y, x1 - (90 if r % 2 else 150), y + h], radius=h // 2, fill=LINE)
    return img.resize((size, size), Image.LANCZOS)


def main() -> None:
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    images = [draw(s) for s in sizes]
    images[-1].save(HERE / "uncmd.png")
    # One frame per size, each drawn for its size (not scaled by Windows).
    images[-1].save(HERE / "uncmd.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])


if __name__ == "__main__":
    main()
