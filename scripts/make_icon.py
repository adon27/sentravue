"""Generates the Sentravue application icon source (assets/icon-source.png).

Pure standard library so that it runs without extra packages. The result is
fed to `npx tauri icon` to produce every required size.

Design: navy rounded square, a lens (concentric rings) and a status dot.
"""

import math
import struct
import sys
import zlib

SIZE = 1024
SS = 3  # supersampling factor per axis for anti-aliasing


def lerp(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


def rounded_rect_inside(x, y, size, radius):
    cx = min(max(x, radius), size - radius)
    cy = min(max(y, radius), size - radius)
    return (x - cx) ** 2 + (y - cy) ** 2 <= radius * radius


def sample(x, y):
    """Returns (r, g, b, a) for a point in 0..SIZE coordinates."""
    if not rounded_rect_inside(x, y, SIZE, 224):
        return (0, 0, 0, 0)
    t = y / SIZE
    color = lerp((16, 42, 82), (8, 20, 44), t)  # navy gradient

    cx, cy = SIZE / 2, SIZE / 2 + 10
    d = math.hypot(x - cx, y - cy)
    if d <= 330:
        color = (226, 233, 244)  # outer ring
    if d <= 286:
        color = (12, 28, 58)  # lens barrel
    if d <= 206:
        color = (37, 99, 190)  # iris
    if d <= 150:
        color = lerp((58, 134, 232), (24, 70, 150), min(d / 150, 1))
    if d <= 78:
        color = (6, 14, 30)  # pupil
    # specular highlight
    if math.hypot(x - (cx - 62), y - (cy - 66)) <= 34:
        color = (235, 242, 252)
    # status dot, top right
    if math.hypot(x - 800, y - 224) <= 52:
        color = (52, 199, 120)
    return (color[0], color[1], color[2], 255)


def render():
    rows = []
    n = SS * SS
    for py in range(SIZE):
        row = bytearray([0])  # filter type 0
        for px in range(SIZE):
            r = g = b = a = 0.0
            for sy in range(SS):
                for sx in range(SS):
                    cr, cg, cb, ca = sample(px + (sx + 0.5) / SS, py + (sy + 0.5) / SS)
                    w = ca / 255
                    r += cr * w
                    g += cg * w
                    b += cb * w
                    a += ca
            alpha = a / n
            if a > 0:
                scale = 255 / a
                row += bytes((int(r * scale + 0.5), int(g * scale + 0.5), int(b * scale + 0.5), int(alpha + 0.5)))
            else:
                row += b"\x00\x00\x00\x00"
        rows.append(bytes(row))
    return b"".join(rows)


def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else "assets/icon-source.png"
    raw = render()
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    with open(out, "wb") as f:
        f.write(png)
    print(f"wrote {out} ({len(png)} bytes)")


if __name__ == "__main__":
    main()
