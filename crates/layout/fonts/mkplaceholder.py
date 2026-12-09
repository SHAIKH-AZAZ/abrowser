import sys

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

fb = FontBuilder(1000, isTTF=True)
names = [".notdef", "space", "obj"]
fb.setupGlyphOrder(names)
fb.setupCharacterMap({0x20: "space", 0x200E: "obj", 0x200F: "obj", 0x2063: "obj", 0xFFFC: "obj"})
empty = TTGlyphPen(None).glyph()
fb.setupGlyf({name: empty for name in names})
fb.setupHorizontalMetrics({name: (0, 0) for name in names})
fb.setupHorizontalHeader(ascent=0, descent=0)
fb.setupNameTable(
    {
        "familyName": "BrowserPlaceholder",
        "styleName": "Regular",
        "psName": "BrowserPlaceholder-Regular",
    }
)
fb.setupOS2(sTypoAscender=0, sTypoDescender=0, usWinAscent=0, usWinDescent=0)
fb.setupPost()
fb.save(sys.argv[1])
