"""Rebuild the Linux and web fallback: uv run scripts/build-emoji-font.py NotoColorEmoji.ttf

Source: https://github.com/googlefonts/noto-emoji/blob/v2.051/fonts/NotoColorEmoji.ttf
assets/fonts/OFL.txt includes the source copyright and fonts/LICENSE.
"""
# /// script
# dependencies = ["fonttools==4.69.1", "pillow==13.0.0"]
# ///

import hashlib
import sys
from io import BytesIO
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.ttLib import TTFont
from PIL import Image

assets = Path(__file__).resolve().parents[1] / "assets/fonts"
source = Path(sys.argv[1]).read_bytes()
if hashlib.sha256(source).hexdigest() != "72a635cb3d2f3524c51620cdde406b217204e8a6a06c6a096ff8ed4b5fd6e27b":
    sys.exit("Expected NotoColorEmoji.ttf from v2.051")
font = TTFont(BytesIO(source), recalcTimestamp=False)

# GPUI 0.3.14 identifies color bitmaps by PostScript name (NotoColorEmoji).
# Give the compact face a distinct family so it cannot collide with system Noto.
for name in font["name"].names:
    if name.nameID in (1, 3, 4):
        name.string = "Nacho Color Emoji".encode(name.getEncoding())
    elif name.nameID == 13:
        name.string = (assets / "OFL.txt").read_text(encoding="utf-8").encode(name.getEncoding())

# GPUI requires an 'm' mapping even for explicit fallback faces, but always
# shapes ASCII with the primary face. Never select this as a primary font.
font.getBestCmap()[ord("m")] = "space"

# Cosmic Text matches the weight of the surrounding text. The same color
# bitmaps serve every weight, including bold headings and semibold buttons.
FontBuilder(font=font).setupFvar([("wght", 100, 400, 900, "Weight")], [])


# Reduce the 109 ppem strike to UI size, retaining all glyphs and GSUB sequences.
def scaled(value):
    return round(value * 41 / 109)


strike = font["CBLC"].strikes[0].bitmapSizeTable
strike.ppemX = strike.ppemY = 41
for axis in (strike.hori, strike.vert):
    axis.ascender = scaled(axis.ascender)
    axis.descender = scaled(axis.descender)
    axis.widthMax = scaled(axis.widthMax)

for glyph in font["CBDT"].strikeData[0].values():
    metrics = glyph.metrics
    for field in ("width", "height", "BearingX", "BearingY", "Advance"):
        setattr(metrics, field, scaled(getattr(metrics, field)))
    image = Image.open(BytesIO(glyph.imageData)).convert("RGBA")
    image = image.resize((metrics.width, metrics.height), Image.Resampling.LANCZOS)
    output = BytesIO()
    image.quantize(64).save(output, "PNG", optimize=True)
    glyph.imageData = output.getvalue()

font.save(assets / "NachoColorEmoji.ttf")
