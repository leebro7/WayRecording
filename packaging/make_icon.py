#!/usr/bin/env python3
"""Generate the WayRecording 256x256 PNG icon (no external assets needed)."""
import math
import struct
import sys
import zlib

W = H = 256
BLUE = (30, 136, 229)
WHITE = (255, 255, 255)
RED = (255, 72, 64)


def sample(x: float, y: float) -> tuple[int, int, int, int]:
    cx = cy = 128.0
    hw = hh = 112.0
    r = 48.0
    # Signed distance to a rounded rectangle (16..240).
    dx = max(abs(x - cx) - (hw - r), 0.0)
    dy = max(abs(y - cy) - (hh - r), 0.0)
    if math.hypot(dx, dy) - r > 0.0:
        return (0, 0, 0, 0)
    dist = math.hypot(x - cx, y - cy)
    if 48.0 <= dist <= 62.0:
        return (*WHITE, 255)  # white record ring
    if dist < 36.0:
        return (*RED, 255)    # red record dot
    return (*BLUE, 255)


raw = bytearray()
for y in range(H):
    raw.append(0)  # PNG filter: None
    for x in range(W):
        r = g = b = a = 0.0
        # 3x3 supersampling for smooth edges.
        for sy in (0.25, 0.5, 0.75):
            for sx in (0.25, 0.5, 0.75):
                pr, pg, pb, pa = sample(x + sx, y + sy)
                r += pr * pa
                g += pg * pa
                b += pb * pa
                a += pa
        if a > 0:
            raw.extend((round(r / a), round(g / a), round(b / a), round(a / 9.0)))
        else:
            raw.extend((0, 0, 0, 0))


def chunk(t: bytes, d: bytes) -> bytes:
    c = t + d
    return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)


png = (
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 6, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    + chunk(b"IEND", b"")
)

out = sys.argv[1] if len(sys.argv) > 1 else "wayrecording.png"
with open(out, "wb") as f:
    f.write(png)
print(f"icon written to {out}")
