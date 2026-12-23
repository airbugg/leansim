#!/usr/bin/env python3
"""Draws results-light.svg and results-dark.svg, the chart at the top of the README.

    pip install fonttools brotli
    npm pack @fontsource/grandstander @fontsource/hanken-grotesk     # unpack each into <fonts>/<name>
    python3 docs/assets/results.py <fonts>

The numbers are the ones in the README's results tables. Text becomes outlines, because a picture on GitHub can't load fonts.
"""
import pathlib
import sys
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

# What was measured, regular, leansim, unit, how the difference reads.
ROWS = [
    ("Memory, one simulator", 2366, 541, " MiB", "4.4x less"),
    ("Processes, one simulator", 239, 74, "", "3.2x fewer"),
    ("Peak memory, two simulators running tests", 6435, 1828, " MiB", "3.5x less"),
    ("Test run on two simulators", 265, 210, " s", "21% shorter"),
]
THEMES = {
    "light": dict(ink="#4A1040", soft="#7A5872", bar="#E3D6DF", tape="#FFC61A", tick="#4A1040"),
    "dark": dict(ink="#FFF1E0", soft="#BBA6B6", bar="#4B3A48", tape="#FFC61A", tick="#4A1040"),
}
WIDTH, LEFT, BAR, HEIGHT, STEP, TOP = 880, 8, 590, 15, 86, 44

fonts = pathlib.Path(sys.argv[1])


def load(name, weight):
    return TTFont(next(fonts.rglob(f"{name}-latin-{weight}-normal.woff2")))


FACES = {"big": load("grandstander", 800), "text": load("hanken-grotesk", 500), "bold": load("hanken-grotesk", 700)}


def text(face, size, x, y, words, fill, end=False):
    font = FACES[face]
    glyphs, names, scale = font.getGlyphSet(), font.getBestCmap(), size / font["head"].unitsPerEm
    chosen = [glyphs[names[ord(c)]] for c in words]
    if end:
        x -= sum(g.width for g in chosen) * scale
    pen = SVGPathPen(glyphs, ntos=lambda v: f"{v:.1f}".rstrip("0").rstrip("."))
    for g in chosen:
        g.draw(TransformPen(pen, (scale, 0, 0, -scale, x, y)))
        x += g.width * scale
    return f'<path fill="{fill}" d="{pen.getCommands()}"/>', x


def bar(x, y, width, fill):
    r = 4
    return (f'<path fill="{fill}" d="M{x} {y}H{x + width - r:.1f}a{r} {r} 0 0 1 {r} {r}v{HEIGHT - 2 * r}'
            f'a{r} {r} 0 0 1 -{r} {r}H{x}Z"/>')


def tape(x, y, width, theme):
    """A bar that looks like the logo's measuring tape."""
    ticks = "".join(f"M{x + at} {y}v{7 if i % 5 == 4 else 4}" for i, at in enumerate(range(10, int(width) - 6, 10)))
    return bar(x, y, width, theme["tape"]) + f'<path stroke="{theme["tick"]}" stroke-width="1.6" d="{ticks}"/>'


for name, theme in THEMES.items():
    out = []
    words = "; ".join(f"{what}: {a:,}{unit} regular, {b:,}{unit} with leansim, {diff}" for what, a, b, unit, diff in ROWS)
    out.append(bar(LEFT, 6, 22, theme["bar"]))
    out.append(text("text", 15, LEFT + 30, 19, "Regular simulator", theme["soft"])[0])
    out.append(tape(LEFT + 180, 6, 32, theme))
    out.append(text("bold", 15, LEFT + 220, 19, "With leansim", theme["ink"])[0])
    for i, (what, a, b, unit, diff) in enumerate(ROWS):
        y = TOP + i * STEP
        out.append(text("bold", 16, LEFT, y + 16, what, theme["ink"])[0])
        full, part = BAR - 80, (BAR - 80) * b / a
        out.append(bar(LEFT, y + 26, full, theme["bar"]))
        out.append(text("text", 15, LEFT + full + 9, y + 39, f"{a:,}{unit}", theme["soft"])[0])
        out.append(tape(LEFT, y + 26 + HEIGHT + 3, part, theme))
        out.append(text("bold", 15, LEFT + part + 9, y + 57, f"{b:,}{unit}", theme["ink"])[0])
        out.append(text("big", 31, WIDTH - 8, y + 53, diff, theme["ink"], end=True)[0])
    height = TOP + len(ROWS) * STEP - 14
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {height}" role="img" aria-label="{words}">' + "".join(out) + "</svg>\n"
    pathlib.Path(__file__).with_name(f"results-{name}.svg").write_text(svg)
