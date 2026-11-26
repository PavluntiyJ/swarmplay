#!/usr/bin/env python3
"""Generates every Swarmplay icon file from one square source PNG.

Usage (from the repository root; needs Python 3.9+ and Pillow: `pip install pillow`):

    python scripts/generate-icons.py                      # uses assets/icon/swarmplay-source.png
    python scripts/generate-icons.py path/to/new-icon.png # replace the icon in one command
    python scripts/generate-icons.py --preview build/icon-preview.png

Optional simplified drawing for the smallest size: if assets/icon/swarmplay-source-small.png
exists, the SMALL_SIZES icons (16 px) are rendered from it instead, because fine details of the
main drawing turn into noise at that size. `--small path/to/small.png` replaces it. Passing a
new main source without `--small` deletes the old simplified drawing, so it never goes stale.

Outputs (all committed to the repository):

    assets/icon/png/swarmplay-<N>.png            N = 16 24 32 48 64 128 256 512 1024
    assets/icon/swarmplay.ico                    16 24 32 48 64 128 256 (exe, installer, mpv window)
    packaging/linux/icons/hicolor/<N>x<N>/apps/swarmplay.png   N = 16 ... 512 (Phase 3 packages)

The drawing is cropped to its visible pixels and re-centered on a square canvas where it fills
FILL (~90%) of the side, so the margins stay minimal at every size. Downscaling uses Lanczos on
premultiplied alpha, so edges do not pick up dark fringes. If the source is passed as an
argument it is copied to assets/icon/swarmplay-source.png first, so the repository always holds
the source of the committed icons.
"""

from __future__ import annotations

import argparse
import io
import shutil
import struct
import sys
from pathlib import Path

try:
    from PIL import Image
except ImportError:  # pragma: no cover - guidance for a missing dependency
    sys.exit("Pillow is required: python -m pip install pillow")

REPO_ROOT = Path(__file__).resolve().parent.parent
SOURCE = REPO_ROOT / "assets" / "icon" / "swarmplay-source.png"
SMALL_SOURCE = REPO_ROOT / "assets" / "icon" / "swarmplay-source-small.png"
PNG_DIR = REPO_ROOT / "assets" / "icon" / "png"
ICO_PATH = REPO_ROOT / "assets" / "icon" / "swarmplay.ico"
HICOLOR_DIR = REPO_ROOT / "packaging" / "linux" / "icons" / "hicolor"

PNG_SIZES = (16, 24, 32, 48, 64, 128, 256, 512, 1024)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
HICOLOR_SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
# Sizes rendered from SMALL_SOURCE when it exists.
SMALL_SIZES = (16,)

# Share of the canvas side taken by the drawing's larger dimension.
FILL = 0.90
# Pixels with alpha at or below this are treated as background noise and cleared.
ALPHA_NOISE = 8
# Canvas size for the cropped master before downscaling.
MASTER = 2048


def load_master(path: Path) -> Image.Image:
    """Crops the drawing to its visible pixels and centers it on a square transparent canvas."""
    img = Image.open(path).convert("RGBA")
    alpha = img.getchannel("A").point(lambda a: 0 if a <= ALPHA_NOISE else a)
    img.putalpha(alpha)
    bbox = alpha.getbbox()
    if bbox is None:
        sys.exit(f"{path}: image is fully transparent")
    drawing = img.crop(bbox)
    scale = MASTER * FILL / max(drawing.size)
    target = (max(1, round(drawing.width * scale)), max(1, round(drawing.height * scale)))
    drawing = resize(drawing, target)
    canvas = Image.new("RGBA", (MASTER, MASTER), (0, 0, 0, 0))
    canvas.alpha_composite(
        drawing, ((MASTER - drawing.width) // 2, (MASTER - drawing.height) // 2)
    )
    return canvas


def resize(img: Image.Image, size: tuple[int, int]) -> Image.Image:
    """Lanczos resize on premultiplied alpha (no dark halo around anti-aliased edges)."""
    return img.convert("RGBa").resize(size, Image.Resampling.LANCZOS).convert("RGBA")


def png_bytes(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="PNG", optimize=True)
    return buf.getvalue()


def bmp_icon_entry(img: Image.Image) -> bytes:
    """32-bit BGRA DIB with an AND mask, the most widely supported ICO image format."""
    width, height = img.size
    header = struct.pack(
        "<IiiHHIIiiII", 40, width, height * 2, 1, 32, 0, 0, 0, 0, 0, 0
    )
    pixels = bytearray()
    for y in range(height - 1, -1, -1):  # bottom-up rows
        for x in range(width):
            r, g, b, a = img.getpixel((x, y))
            pixels += bytes((b, g, r, a))
    mask_stride = ((width + 31) // 32) * 4
    mask = bytearray()
    for y in range(height - 1, -1, -1):
        row = bytearray(mask_stride)
        for x in range(width):
            if img.getpixel((x, y))[3] == 0:
                row[x // 8] |= 0x80 >> (x % 8)
        mask += row
    return header + bytes(pixels) + bytes(mask)


def write_ico(path: Path, images: dict[int, Image.Image]) -> None:
    """ICO with BMP entries below 256 px and a PNG entry at 256 px (Windows Vista+ layout)."""
    entries = []
    for size in sorted(images):
        data = png_bytes(images[size]) if size >= 256 else bmp_icon_entry(images[size])
        entries.append((size, data))
    out = bytearray(struct.pack("<HHH", 0, 1, len(entries)))
    offset = 6 + 16 * len(entries)
    for size, data in entries:
        dim = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    for _, data in entries:
        out += data
    path.write_bytes(bytes(out))


def write_preview(path: Path, images: dict[int, Image.Image]) -> None:
    """16/32/48 side by side at 1x and enlarged 4x, on light and dark backgrounds."""
    sizes = (16, 32, 48)
    zoom = 4
    gap = 16
    row_h = 48 * zoom + 2 * gap
    width = gap + sum(s + gap for s in sizes) + sum(s * zoom + gap for s in sizes)
    preview = Image.new("RGBA", (width, row_h * 2), (0, 0, 0, 255))
    for row, bg in enumerate(((243, 243, 243, 255), (32, 32, 32, 255))):
        band = Image.new("RGBA", (width, row_h), bg)
        x = gap
        for size in sizes:
            band.alpha_composite(images[size], (x, (row_h - size) // 2))
            x += size + gap
        for size in sizes:
            big = images[size].resize((size * zoom, size * zoom), Image.Resampling.NEAREST)
            band.alpha_composite(big, (x, (row_h - size * zoom) // 2))
            x += size * zoom + gap
        preview.alpha_composite(band, (0, row * row_h))
    path.parent.mkdir(parents=True, exist_ok=True)
    preview.save(path)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("source", nargs="?", type=Path, help="new square source PNG")
    parser.add_argument("--small", type=Path, help="simplified source PNG for 16 px")
    parser.add_argument("--preview", type=Path, help="also write a 16/32/48 preview PNG here")
    args = parser.parse_args()

    SOURCE.parent.mkdir(parents=True, exist_ok=True)
    if args.source is not None and args.source.resolve() != SOURCE.resolve():
        shutil.copyfile(args.source, SOURCE)
        print(f"Copied {args.source} -> {SOURCE.relative_to(REPO_ROOT)}")
        if args.small is None and SMALL_SOURCE.exists():
            SMALL_SOURCE.unlink()
            print(f"Removed stale {SMALL_SOURCE.relative_to(REPO_ROOT)} (pass --small to keep one)")
    if args.small is not None and args.small.resolve() != SMALL_SOURCE.resolve():
        shutil.copyfile(args.small, SMALL_SOURCE)
        print(f"Copied {args.small} -> {SMALL_SOURCE.relative_to(REPO_ROOT)}")

    master = load_master(SOURCE)
    images = {size: resize(master, (size, size)) for size in PNG_SIZES}
    if SMALL_SOURCE.exists():
        small_master = load_master(SMALL_SOURCE)
        for size in SMALL_SIZES:
            images[size] = resize(small_master, (size, size))

    PNG_DIR.mkdir(parents=True, exist_ok=True)
    for size in PNG_SIZES:
        (PNG_DIR / f"swarmplay-{size}.png").write_bytes(png_bytes(images[size]))

    write_ico(ICO_PATH, {size: images[size] for size in ICO_SIZES})

    for size in HICOLOR_SIZES:
        target = HICOLOR_DIR / f"{size}x{size}" / "apps" / "swarmplay.png"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(png_bytes(images[size]))

    if args.preview is not None:
        write_preview(args.preview, images)
        print(f"Preview -> {args.preview}")

    print(
        f"Wrote {len(PNG_SIZES)} PNGs, {ICO_PATH.relative_to(REPO_ROOT)} "
        f"({', '.join(map(str, ICO_SIZES))}), and {len(HICOLOR_SIZES)} hicolor icons"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
