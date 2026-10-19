#!/usr/bin/env python3
"""Extract the glyphs of Mango's substitute IPL font from the public-domain X11 misc-fixed 10x20 BDF.

    python scripts/extract-font.py <path to 10x20.bdf>

The source (CLEAN-ROOM "The substitute IPL font"): xorg/font/misc-misc at commit
c4e2af05583764fae3d0b2aa20d5c93b031cbcbf, 10x20.bdf, "Public domain font.  Share and enjoy."
(its COPYING). The script checks the file's SHA-256 and writes mango-core/font/ansi.bdf: the
glyphs for the bytes 20h-FFh of Windows-1252 (the "ANSI" font), each re-numbered by its byte
(ENCODING), in BDF. Bytes that Windows-1252 leaves undefined, and 7Fh, get no glyph (blank).
The output is deterministic and committed; mango-core's build.rs turns it into the ROM image.
"""

import hashlib
import os
import sys

UPSTREAM_SHA256 = "3480bcb4a20b67fe7fb88e01f179caf781954e642c3a7a77f325de1a435c1208"
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "mango-core", "font", "ansi.bdf")


def main():
    data = open(sys.argv[1], "rb").read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != UPSTREAM_SHA256:
        sys.exit(f"unexpected 10x20.bdf (sha256 {digest})")
    lines = data.decode("ascii").splitlines()
    glyphs = {}
    i = lines.index("ENDPROPERTIES") + 1
    while i < len(lines):
        if lines[i].startswith("STARTCHAR"):
            end = lines.index("ENDCHAR", i)
            block = lines[i : end + 1]
            code = next(int(l.split()[1]) for l in block if l.startswith("ENCODING "))
            glyphs[code] = block
            i = end + 1
        else:
            i += 1
    out = []
    for byte in range(0x20, 0x100):
        if byte == 0x7F:
            continue
        try:
            cp = ord(bytes([byte]).decode("cp1252"))
        except UnicodeDecodeError:
            continue
        block = glyphs[cp]
        out.append([f"ENCODING {byte}" if l.startswith("ENCODING ") else l for l in block])
    header = [
        "STARTFONT 2.1",
        'COMMENT "Mango\'s substitute IPL font (ANSI, Windows-1252 20h-FFh), by scripts/extract-font.py"',
        'COMMENT "from xorg/font/misc-misc c4e2af05583764fae3d0b2aa20d5c93b031cbcbf 10x20.bdf"',
        "FONT -Misc-Fixed-Medium-R-Normal--20-200-75-75-C-100-ISO10646-1",
        "SIZE 20 75 75",
        "FONTBOUNDINGBOX 10 20 0 -4",
        "STARTPROPERTIES 3",
        "FONT_ASCENT 16",
        "FONT_DESCENT 4",
        'COPYRIGHT "Public domain font.  Share and enjoy."',
        "ENDPROPERTIES",
        f"CHARS {len(out)}",
    ]
    text = "\n".join(header + [l for b in out for l in b] + ["ENDFONT"]) + "\n"
    with open(OUT, "w", encoding="ascii", newline="\n") as f:
        f.write(text)
    print(f"{len(out)} glyphs -> {os.path.normpath(OUT)}")


if __name__ == "__main__":
    main()
