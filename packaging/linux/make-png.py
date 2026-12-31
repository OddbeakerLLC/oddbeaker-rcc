#!/usr/bin/env python3
"""Generate the PNG icons for Linux packaging (deb + AppImage).

Same visual as the in-app tray icon (crates/rcc-app/src/tray.rs `icon_rgba`):
a green disc with a dark rim, transparent corners. Pure stdlib PNG encoder
(zlib + CRC, no PIL). Sizes: 32x32 and 48x48 (hicolor).

Usage: python3 make-png.py [output-dir]  (default: the directory of this file)
"""
import struct
import sys
import zlib
from pathlib import Path

RGB = (46, 160, 67)
RIM = tuple(c // 2 for c in RGB)


def disc_rgba(size: int) -> bytes:
    """RGBA rows, top-down (same geometry as tray::icon_rgba)."""
    center = (size - 1) / 2
    radius = size * (12.5 / 32.0)
    out = bytearray()
    for y in range(size):
        for x in range(size):
            dx, dy = x - center, y - center
            dist = (dx * dx + dy * dy) ** 0.5
            if dist <= radius - 1.5 * (size / 32.0):
                out += bytes((*RGB, 255))
            elif dist <= radius:
                out += bytes((*RIM, 255))
            else:
                out += bytes((0, 0, 0, 0))
    return bytes(out)


def png(width: int, height: int, rgba: bytes) -> bytes:
    def chunk(typ: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + typ
            + data
            + struct.pack(">I", zlib.crc32(typ + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    raw = b"".join(b"\x00" + rgba[y * width * 4 : (y + 1) * width * 4] for y in range(height))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


if __name__ == "__main__":
    outdir = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent
    for size in (32, 48):
        p = outdir / f"rcc-{size}.png"
        p.write_bytes(png(size, size, disc_rgba(size)))
        print(f"wrote {p} ({p.stat().st_size} bytes)")
