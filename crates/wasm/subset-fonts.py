#!/usr/bin/env python3
"""Make small font files for the WebGPU renderer. Requires fontTools.

Example with Noto fonts:
  crates/wasm/subset-fonts.py --latin NotoSansMono-Regular.ttf \\
    --latin-bold NotoSansMono-Bold.ttf --japanese NotoSansCJK-Regular.ttc

Keep the license of each source font with the files that you distribute.
"""

import argparse
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTCollection

# The renderer draws box, block, Braille and Powerline symbols itself.
LATIN = [(0x20, 0x24F), (0x370, 0x4FF), (0x1E00, 0x1EFF), (0x2000, 0x206F), (0x20A0, 0x20BF),
         (0x2100, 0x214F), (0x2190, 0x22FF), (0x2300, 0x23FF), (0x25A0, 0x25FF), (0x2600, 0x26FF), (0x2713, 0x2718)]


def japanese():
    """JIS X 0208 with half-width katakana: 6,879 characters plus 63 half-width forms."""
    characters = set(range(0xFF61, 0xFFA0))
    for lead in range(0xA1, 0xFF):
        for trail in range(0xA1, 0xFF):
            try:
                characters.add(ord(bytes([lead, trail]).decode("euc_jp")))
            except UnicodeDecodeError:
                pass
    return characters


def face_index(path, family):
    if path.suffix.lower() not in (".ttc", ".otc"):
        return -1
    fonts = TTCollection(path, lazy=True).fonts
    names = [font["name"].getDebugName(1) or "" for font in fonts]
    matches = [i for i, name in enumerate(names) if family.lower() in name.lower()]
    if not matches:
        raise SystemExit(f"{path} has no {family!r} face. It contains: {', '.join(names)}")
    return matches[0]


def write(source, characters, output, family, features):
    options = subset.Options(font_number=face_index(source, family), name_IDs=[1, 2, 4, 6],
                             layout_features=features)
    font = subset.load_font(str(source), options)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=characters)
    subsetter.subset(font)
    covered = len(font.getBestCmap())
    subset.save_font(font, str(output), options)
    print(f"{output}: {covered} characters, {output.stat().st_size / 1024:.0f} KiB before HTTP compression")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--latin", type=Path)
    parser.add_argument("--latin-bold", type=Path)
    parser.add_argument("--japanese", type=Path)
    parser.add_argument("--japanese-family", default="Mono CJK JP", help="face to select in a font collection")
    parser.add_argument("--output", type=Path, default=Path(__file__).parent / "example/fonts")
    args = parser.parse_args()
    if not (args.latin or args.latin_bold or args.japanese):
        parser.error("supply at least one source font")
    args.output.mkdir(parents=True, exist_ok=True)
    latin = {code for first, last in LATIN for code in range(first, last + 1)}
    for source, characters, name in ((args.latin, latin, "latin"), (args.latin_bold, latin, "latin-bold"),
                                     (args.japanese, japanese(), "japanese")):
        if source:
            suffix = ".otf" if source.suffix.lower() in (".otf", ".ttc", ".otc") else ".ttf"
            # Vertical and variant Japanese forms double the size, and cells never use them.
            write(source, characters, args.output / (name + suffix), args.japanese_family,
                  [] if name == "japanese" else ["*"])


if __name__ == "__main__":
    main()
