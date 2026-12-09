#!/usr/bin/env python3
"""Draw the synthetic P60 used by probe.sh's image check.

Standard library only (zlib + struct), so the PNG can be rebuilt anywhere with
`python3 spikes/provider/make_png.py`. The text is invented and stamped SYNTHETIC:
it is not a real person's document.
"""

import struct
import sys
import zlib
from pathlib import Path

# Text a vision model should be able to read and classify as a P60.
LINES = [
    "SYNTHETIC - NOT A REAL DOCUMENT",
    "",
    "HMRC",
    "P60 END OF YEAR CERTIFICATE",
    "TAX YEAR 2024 TO 2025",
    "",
    "EMPLOYEE: ALEX EXAMPLE",
    "EMPLOYER: EXAMPLE LTD",
    "PAY IN THIS EMPLOYMENT: 31,250.00",
    "TAX DEDUCTED: 3,744.00",
    "DATE ISSUED: 20 MAY 2025",
]

# 5x7 bitmap font: each glyph is 7 rows of 5 pixels ("#" = ink).
FONT = {
    "A": [" ### ", "#   #", "#   #", "#####", "#   #", "#   #", "#   #"],
    "B": ["#### ", "#   #", "#   #", "#### ", "#   #", "#   #", "#### "],
    "C": [" ### ", "#   #", "#    ", "#    ", "#    ", "#   #", " ### "],
    "D": ["#### ", "#   #", "#   #", "#   #", "#   #", "#   #", "#### "],
    "E": ["#####", "#    ", "#    ", "#### ", "#    ", "#    ", "#####"],
    "F": ["#####", "#    ", "#    ", "#### ", "#    ", "#    ", "#    "],
    "G": [" ### ", "#   #", "#    ", "# ###", "#   #", "#   #", " ####"],
    "H": ["#   #", "#   #", "#   #", "#####", "#   #", "#   #", "#   #"],
    "I": [" ### ", "  #  ", "  #  ", "  #  ", "  #  ", "  #  ", " ### "],
    "J": ["  ###", "   # ", "   # ", "   # ", "   # ", "#  # ", " ##  "],
    "K": ["#   #", "#  # ", "# #  ", "##   ", "# #  ", "#  # ", "#   #"],
    "L": ["#    ", "#    ", "#    ", "#    ", "#    ", "#    ", "#####"],
    "M": ["#   #", "## ##", "# # #", "# # #", "#   #", "#   #", "#   #"],
    "N": ["#   #", "#   #", "##  #", "# # #", "#  ##", "#   #", "#   #"],
    "O": [" ### ", "#   #", "#   #", "#   #", "#   #", "#   #", " ### "],
    "P": ["#### ", "#   #", "#   #", "#### ", "#    ", "#    ", "#    "],
    "Q": [" ### ", "#   #", "#   #", "#   #", "# # #", "#  # ", " ## #"],
    "R": ["#### ", "#   #", "#   #", "#### ", "# #  ", "#  # ", "#   #"],
    "S": [" ####", "#    ", "#    ", " ### ", "    #", "    #", "#### "],
    "T": ["#####", "  #  ", "  #  ", "  #  ", "  #  ", "  #  ", "  #  "],
    "U": ["#   #", "#   #", "#   #", "#   #", "#   #", "#   #", " ### "],
    "V": ["#   #", "#   #", "#   #", "#   #", "#   #", " # # ", "  #  "],
    "W": ["#   #", "#   #", "#   #", "# # #", "# # #", "# # #", " # # "],
    "X": ["#   #", "#   #", " # # ", "  #  ", " # # ", "#   #", "#   #"],
    "Y": ["#   #", "#   #", " # # ", "  #  ", "  #  ", "  #  ", "  #  "],
    "Z": ["#####", "    #", "   # ", "  #  ", " #   ", "#    ", "#####"],
    "0": [" ### ", "#   #", "#  ##", "# # #", "##  #", "#   #", " ### "],
    "1": ["  #  ", " ##  ", "  #  ", "  #  ", "  #  ", "  #  ", " ### "],
    "2": [" ### ", "#   #", "    #", "   # ", "  #  ", " #   ", "#####"],
    "3": ["#####", "   # ", "  #  ", "   # ", "    #", "#   #", " ### "],
    "4": ["   # ", "  ## ", " # # ", "#  # ", "#####", "   # ", "   # "],
    "5": ["#####", "#    ", "#### ", "    #", "    #", "#   #", " ### "],
    "6": ["  ## ", " #   ", "#    ", "#### ", "#   #", "#   #", " ### "],
    "7": ["#####", "    #", "   # ", "  #  ", " #   ", " #   ", " #   "],
    "8": [" ### ", "#   #", "#   #", " ### ", "#   #", "#   #", " ### "],
    "9": [" ### ", "#   #", "#   #", " ####", "    #", "   # ", " ##  "],
    " ": ["     "] * 7,
    "-": ["     ", "     ", "     ", "#####", "     ", "     ", "     "],
    ":": ["     ", "  #  ", "  #  ", "     ", "  #  ", "  #  ", "     "],
    ".": ["     ", "     ", "     ", "     ", "     ", " ##  ", " ##  "],
    ",": ["     ", "     ", "     ", "     ", " ##  ", "  #  ", " #   "],
}

SCALE = 3  # each font pixel becomes a SCALE x SCALE block
MARGIN = 24
CHAR_W = 6 * SCALE  # 5 pixels + 1 pixel gap
LINE_H = 10 * SCALE  # 7 pixels + 3 pixel gap


def render(lines):
    width = MARGIN * 2 + CHAR_W * max(len(line) for line in lines)
    height = MARGIN * 2 + LINE_H * len(lines)
    # Grayscale image, 255 = white paper.
    pixels = [[255] * width for _ in range(height)]
    for row, line in enumerate(lines):
        for col, ch in enumerate(line):
            glyph = FONT[ch]
            for gy, bits in enumerate(glyph):
                for gx, bit in enumerate(bits):
                    if bit != "#":
                        continue
                    x0 = MARGIN + col * CHAR_W + gx * SCALE
                    y0 = MARGIN + row * LINE_H + gy * SCALE
                    for dy in range(SCALE):
                        for dx in range(SCALE):
                            pixels[y0 + dy][x0 + dx] = 0
    return width, height, pixels


def png_bytes(width, height, pixels):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    # Filter byte 0 (none) before each row; bit depth 8, colour type 0 (grayscale).
    raw = b"".join(b"\x00" + bytes(row) for row in pixels)
    header = struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def main():
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).with_name("sample-p60.png")
    width, height, pixels = render(LINES)
    out.write_bytes(png_bytes(width, height, pixels))
    print(f"wrote {out} ({width}x{height})")


if __name__ == "__main__":
    main()
