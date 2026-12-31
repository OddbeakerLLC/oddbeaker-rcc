#!/usr/bin/env python3
"""Generate packaging/windows/rcc.ico — the RCC tray/installer icon.

Same visual as the in-app tray icon (crates/rcc-app/src/tray.rs `icon_rgba`):
a colored disc with a dark rim, transparent corners. Green = control enabled
(the installer/shortcut default state). Pure stdlib: writes 32bpp
BMP-in-ICO entries (no PNG, no PIL), sizes 16/32/48.

Usage: python3 make-ico.py [output.ico]  (default: rcc.ico next to this file)
"""
import struct
import sys
from pathlib import Path

# Same palette as tray.rs: green enabled / dark rim.
RGB = (46, 160, 67)
RIM = tuple(c // 2 for c in RGB)


def disc_rgba(size: int) -> list[tuple[int, int, int, int]]:
    """RGBA disc, top-down rows (same geometry as tray::icon_rgba)."""
    center = (size - 1) / 2
    radius = size * (12.5 / 32.0)
    px: list[tuple[int, int, int, int]] = []
    for y in range(size):
        for x in range(size):
            dx, dy = x - center, y - center
            dist = (dx * dx + dy * dy) ** 0.5
            if dist <= radius - 1.5 * (size / 32.0):
                px.append((*RGB, 255))
            elif dist <= radius:
                px.append((*RIM, 255))
            else:
                px.append((0, 0, 0, 0))
    return px


def bmp_entry(size: int) -> bytes:
    """One ICO directory image: BITMAPINFOHEADER + XOR (BGRA, bottom-up) + AND mask."""
    px = disc_rgba(size)
    # XOR data: 32bpp BGRA, rows bottom-up.
    xor = bytearray()
    for y in range(size - 1, -1, -1):
        for x in range(size):
            r, g, b, a = px[y * size + x]
            xor += struct.pack("<BBBB", b, g, r, a)
    # AND mask: 1bpp, rows bottom-up, each row padded to 32 bits.
    # Bit set = transparent (alpha already carries transparency; set both so
    # old parsers that ignore alpha still render the corners cleanly).
    row_bytes = ((size + 31) // 32) * 4
    mask = bytearray()
    for y in range(size - 1, -1, -1):
        row = bytearray(row_bytes)
        for x in range(size):
            if px[y * size + x][3] == 0:
                row[x // 8] |= 0x80 >> (x % 8)
        mask += row
    header = struct.pack(
        "<IiiHHIIiiII",
        40,          # biSize
        size,        # biWidth
        size * 2,    # biHeight (XOR + AND planes)
        1,           # biPlanes
        32,          # biBitCount
        0,           # biCompression (BI_RGB)
        len(xor) + len(mask),
        0, 0, 0, 0,
    )
    return header + bytes(xor) + bytes(mask)


def write_ico(path: Path, sizes: list[int]) -> None:
    entries = [bmp_entry(s) for s in sizes]
    out = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    for size, data in zip(sizes, entries):
        w = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", w, w, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    for data in entries:
        out += data
    path.write_bytes(out)
    print(f"wrote {path} ({len(out)} bytes, sizes {sizes})")


if __name__ == "__main__":
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).with_name("rcc.ico")
    write_ico(out, [16, 32, 48])
