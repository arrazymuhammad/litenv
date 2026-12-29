"""Writes assets/litenv.ico from the same shapes as assets/logo.svg. Run: python scripts/make-icon.py"""
import pathlib
import struct

INK, PAPER, AMBER = (0x16, 0x18, 0x1D), (0xF4, 0xF2, 0xEC), (0xFF, 0xB2, 0x24)
SIZES = (16, 20, 24, 32, 40, 48, 64)
SAMPLES = 4


def colour(x, y):
    """The colour at a point of the 32x32 drawing, or None outside the rounded square."""
    dx, dy = max(8 - x, 0, x - 24), max(8 - y, 0, y - 24)
    if dx * dx + dy * dy > 64:
        return None
    if (7 <= x < 13 and 6 <= y < 26) or (13 <= x < 25 and 20 <= y < 26):
        return PAPER
    if 19 <= x < 26 and 6 <= y < 13:
        return AMBER
    return INK


def bitmap(size):
    """A 32-bit icon image: header, pixels bottom-up as BGRA, then an empty mask."""
    pixels = bytearray()
    for row in reversed(range(size)):
        for col in range(size):
            hits = []
            for i in range(SAMPLES):
                for j in range(SAMPLES):
                    c = colour((col + (i + 0.5) / SAMPLES) * 32 / size, (row + (j + 0.5) / SAMPLES) * 32 / size)
                    if c:
                        hits.append(c)
            r, g, b = (round(sum(c[k] for c in hits) / len(hits)) if hits else 0 for k in range(3))
            pixels += bytes((b, g, r, round(255 * len(hits) / SAMPLES**2)))
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    mask = bytes((size + 31) // 32 * 4 * size)
    return header + bytes(pixels) + mask


def main():
    images = [bitmap(s) for s in SIZES]
    offset = 6 + 16 * len(SIZES)
    directory = struct.pack("<HHH", 0, 1, len(SIZES))
    for size, image in zip(SIZES, images):
        directory += struct.pack("<BBBBHHII", size, size, 0, 0, 1, 32, len(image), offset)
        offset += len(image)
    out = pathlib.Path(__file__).resolve().parent.parent / "assets" / "litenv.ico"
    out.write_bytes(directory + b"".join(images))
    print(out, out.stat().st_size, "bytes")


if __name__ == "__main__":
    main()
