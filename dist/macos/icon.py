#!/usr/bin/env python3
"""Renders AppIcon.icns from dist/branding/andromeda-mark.svg: the tile at 80 % of the canvas, as macOS icons are."""
import pathlib, struct, subprocess, tempfile

HERE = pathlib.Path(__file__).resolve().parent
MARK = HERE.parent / "branding" / "andromeda-mark.svg"
TYPES = {b"ic11": 32, b"ic12": 64, b"ic07": 128, b"ic13": 256, b"ic08": 256, b"ic14": 512, b"ic09": 512, b"ic10": 1024}

def render(size, work):
    tile, out = work / f"tile-{size}.png", work / f"icon-{size}.png"
    side = round(size * 0.8)
    subprocess.run(["rsvg-convert", "-w", str(side), "-h", str(side), "-o", tile, MARK], check=True)
    subprocess.run(["magick", tile, "-background", "none", "-gravity", "center", "-extent", f"{size}x{size}",
                    "-strip", out], check=True)
    return out.read_bytes()

with tempfile.TemporaryDirectory() as tmp:
    pngs = {size: render(size, pathlib.Path(tmp)) for size in sorted(set(TYPES.values()))}
chunks = b"".join(kind + struct.pack(">I", len(pngs[size]) + 8) + pngs[size] for kind, size in TYPES.items())
(HERE / "AppIcon.icns").write_bytes(b"icns" + struct.pack(">I", len(chunks) + 8) + chunks)
