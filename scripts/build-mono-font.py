#!/usr/bin/env python3
"""Builds native/assets/fonts/BatonMono-{Regular,Bold}.ttf: JetBrains Mono with the characters it lacks,
Hangul above all, taken from D2Coding. The React app gets the same mix from a CSS font stack; a single
file gives it on every system, whatever its fallback fonts are.

D2Coding has no bold face, so the bold file draws its characters twice, a little apart.

Needs fonttools 4.60.1 (not a project dependency):
  build-mono-font.py <folder with JetBrainsMono-Regular.ttf and -Bold.ttf 2.304> <D2Coding-Regular.ttf> <out folder>
D2Coding-Regular.ttf is src/assets/fonts/D2Coding-Regular.woff2 unpacked.
"""

import sys
from pathlib import Path

from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

FAMILY = "Baton Mono"
BOLD_SHIFT = 38


def components(font, name, found):
    if name in found:
        return
    found.add(name)
    glyph = font["glyf"][name]
    if glyph.isComposite():
        for part in glyph.components:
            components(font, part.glyphName, found)


def twice(font, name):
    """A glyph that draws `name` twice; overlapping outlines fill as one."""
    pen = TTGlyphPen(font.getGlyphSet())
    pen.addComponent(name, (1, 0, 0, 1, -BOLD_SHIFT // 2, 0))
    pen.addComponent(name, (1, 0, 0, 1, BOLD_SHIFT // 2, 0))
    return pen.glyph()


def build(latin_file, hangul_file, bold, out):
    latin, hangul = TTFont(latin_file), TTFont(hangul_file)
    assert latin["head"].unitsPerEm == hangul["head"].unitsPerEm
    known, theirs = latin.getBestCmap(), hangul.getBestCmap()
    # Narrow characters are 500 wide in D2Coding and 600 here; only the wide ones fit as they are.
    wanted = {code: name for code, name in theirs.items() if code not in known and hangul["hmtx"][name][0] == 1000}

    needed = set()
    for name in wanted.values():
        components(hangul, name, needed)
    order = [name for name in hangul.getGlyphOrder() if name in needed]
    renamed = {name: f"d2.{index}" for index, name in enumerate(order)}
    glyphs, metrics = latin["glyf"], latin["hmtx"]
    for name in order:
        glyph = hangul["glyf"][name]
        if glyph.isComposite():
            for part in glyph.components:
                part.glyphName = renamed[part.glyphName]
        glyph.removeHinting()
        glyphs[renamed[name]] = glyph
        metrics[renamed[name]] = hangul["hmtx"][name]
    final = {name: renamed[name] for name in set(wanted.values())}
    if bold:
        for name in sorted(final):
            drawn = f"{renamed[name]}.bold"
            glyphs[drawn] = twice(latin, renamed[name])
            glyphs[drawn].recalcBounds(glyphs)
            metrics[drawn] = (hangul["hmtx"][name][0], getattr(glyphs[drawn], "xMin", 0))
            final[name] = drawn

    for table in latin["cmap"].tables:
        if table.isUnicode():
            table.cmap.update({code: final[name] for code, name in wanted.items() if table.format != 4 or code < 0x10000})
    # Korean, for systems that choose a font by the scripts it says it has: Wansung, Johab, Hangul blocks.
    os2 = latin["OS/2"]
    os2.recalcUnicodeRanges(latin)
    os2.ulCodePageRange1 |= 1 << 19 | 1 << 21
    # Not all characters have the same width any more, but terminals and editors ask for this flag.
    latin["post"].isFixedPitch = 1

    style = "Bold" if bold else "Regular"
    names = {1: FAMILY, 2: style, 3: f"{FAMILY} {style} 1", 4: f"{FAMILY} {style}", 6: f"BatonMono-{style}"}
    table = latin["name"]
    copyright = f"{table.getDebugName(0)}; {hangul['name'].getDebugName(0)}"
    # Trademarks, typographic family names and designers' descriptions belong to the originals.
    table.names = [record for record in table.names if record.nameID in (5, 13, 14)]
    for name_id, text in {0: copyright, **names}.items():
        table.setName(text, name_id, 3, 1, 0x409)
        table.setName(text, name_id, 1, 0, 0)
    for tag in ("DSIG", "STAT"):
        if tag in latin:
            del latin[tag]
    latin["head"].modified = latin["head"].created
    latin.recalcTimestamp = False
    latin.save(out)
    print(f"{out}: {len(wanted)} characters from D2Coding, {len(latin.getGlyphOrder())} glyphs")


def main():
    latin, hangul, out = map(Path, sys.argv[1:4])
    for style in ("Regular", "Bold"):
        build(latin / f"JetBrainsMono-{style}.ttf", hangul, style == "Bold", out / f"BatonMono-{style}.ttf")


main()
