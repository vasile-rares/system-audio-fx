"""Writes a placeholder tray.ico (16, 24, 32 and 48 px): four equaliser bars on a dark
rounded square. Replace tray.ico with your own icon of the same name; nothing else changes.

    python assets/make_placeholder_icon.py
"""
import struct
from pathlib import Path

BACKGROUND = (24, 28, 38)
BAR = (64, 196, 170)
BAR_HEIGHTS = (0.40, 0.75, 0.55, 0.90)
SIZES = (16, 24, 32, 48)
SUPER = 4  # sub-pixels per pixel side, for smooth edges


def sample(x, y):
    """Colour and alpha (0 or 1) of one point of the unit square."""
    radius = 0.22
    cx = min(max(x, radius), 1 - radius)
    cy = min(max(y, radius), 1 - radius)
    if (x - cx) ** 2 + (y - cy) ** 2 > radius**2:
        return (0, 0, 0, 0.0)
    left, gap, width = 0.17, 0.065, 0.14
    for index, height in enumerate(BAR_HEIGHTS):
        x0 = left + index * (width + gap)
        if x0 <= x <= x0 + width and 0.84 - height * 0.68 <= y <= 0.84:
            return (*BAR, 1.0)
    return (*BACKGROUND, 1.0)


def pixel(size, px, py):
    total = [0.0, 0.0, 0.0, 0.0]
    for sy in range(SUPER):
        for sx in range(SUPER):
            r, g, b, a = sample((px + (sx + 0.5) / SUPER) / size, (py + (sy + 0.5) / SUPER) / size)
            total[0] += r * a
            total[1] += g * a
            total[2] += b * a
            total[3] += a
    count = SUPER * SUPER
    alpha = total[3] / count
    if total[3] == 0:
        return (0, 0, 0, 0)
    return tuple(round(c / total[3]) for c in total[:3]) + (round(alpha * 255),)


def image(size):
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    rows = []
    for py in range(size - 1, -1, -1):  # bottom-up
        row = b""
        for px in range(size):
            r, g, b, a = pixel(size, px, py)
            row += struct.pack("<BBBB", b, g, r, a)
        rows.append(row)
    mask = b"\x00" * (((size + 31) // 32 * 4) * size)
    return header + b"".join(rows) + mask


def main():
    images = [image(size) for size in SIZES]
    out = struct.pack("<HHH", 0, 1, len(SIZES))
    offset = 6 + 16 * len(SIZES)
    for size, data in zip(SIZES, images):
        out += struct.pack("<BBBBHHII", size, size, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    Path(__file__).with_name("tray.ico").write_bytes(out + b"".join(images))


if __name__ == "__main__":
    main()
