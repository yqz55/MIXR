"""Rebuild the six bundled installer fonts with fonttools 4.61.1.

Run from the Rust tree with Python 3.10+ and optional extra UTF-8 copy files:
    python build-support/installer-fonts.py [path/to/extra.json ...]

The release build uses the committed fonts and does not require Python or a
network connection. Variable sources are cached under .work/fonts.
"""
import hashlib
import json
from pathlib import Path
import sys
from urllib.request import urlopen

from fontTools import subset
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables._k_e_r_n import KernTable_format_0
from fontTools.varLib.instancer import instantiateVariableFont


ROOT = Path(__file__).resolve().parents[1]
CACHE = ROOT / ".work/fonts"
OUTPUT = ROOT / "assets/fonts"
REVISION = "d50d12f162efc7bde4ce60f64b03949c56c9f317"
SOURCES = {
    "Geist": (
        "73894e0448cae90a92b6c2f8732b7bb9acb7b94c418bff559dad4a18e1de9659",
        "1781d2806a07d91c4edf4740b88449fab7d0eadad53f7c351b94cd4d4eb8c00f",
    ),
    "NotoSansSC": (
        "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da",
        "1c05c68c34f9708415aada51f17e1b0092d2cea709bf4a94cd38114f9e73d7d9",
    ),
}
WEIGHTS = {"Regular": 400, "Medium": 500, "Bold": 700}


def source(file, path, expected):
    if path.is_file():
        data = path.read_bytes()
    else:
        url = f"https://raw.githubusercontent.com/google/fonts/{REVISION}/ofl/{file}"
        with urlopen(url, timeout=90) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f"Unexpected SHA-256 digest for {file}")
    if not path.exists():
        path.write_bytes(data)


def repertoire():
    # Keep basic user input, punctuation, and all literal product copy.
    chars = set(range(32, 127)) | set(range(160, 256))
    chars.update(map(ord, "，。！？、：；‘’“”《》「」【】（）…—·×→✓"))
    files = set(map(Path, sys.argv[1:]))
    for project in ["apps/installer", "crates/mixr-setup", "crates/mixr-runtime"]:
        for path in (ROOT / project / "src").rglob("*"):
            if path.suffix in {".rs", ".json", ".txt", ".toml"}:
                files.add(path)
    for path in files:
        content = path.read_text(encoding="utf-8-sig")
        if path.suffix == ".json":
            content = json.dumps(json.loads(content), ensure_ascii=False)
        chars.update(map(ord, content))
    return chars


def desktop_kerning(font):
    """Expose Geist's Latin pair positioning to ab_glyph's legacy kern reader."""
    cmap = font.getBestCmap()
    latin = sorted({cmap[c] for c in range(32, 127) if c in cmap})
    pairs = {}
    for lookup in font['GPOS'].table.LookupList.Lookup:
        if lookup.LookupType != 2:
            continue
        for sub in lookup.SubTable:
            assert (sub.ValueFormat1, sub.ValueFormat2) == (4, 0)
            for i, left in enumerate(sub.Coverage.glyphs):
                if left not in latin:
                    continue
                if sub.Format == 1:
                    for rec in sub.PairSet[i].PairValueRecord:
                        if rec.SecondGlyph in latin:
                            pairs[left, rec.SecondGlyph] = rec.Value1.XAdvance
                elif sub.Format == 2:
                    row = sub.Class1Record[sub.ClassDef1.classDefs.get(left, 0)]
                    for right in latin:
                        value = row.Class2Record[sub.ClassDef2.classDefs.get(right, 0)].Value1
                        if value.XAdvance:
                            pairs.setdefault((left, right), value.XAdvance)
    table = newTable('kern')
    table.version = 0
    subtable = KernTable_format_0()
    subtable.version = 0
    subtable.coverage = 1
    subtable.kernTable = pairs
    table.kernTables = [subtable]
    font['kern'] = table


def build(name, requested):
    font_hash, license_hash = SOURCES[name]
    local = CACHE / f"{name}.ttf"
    source(f"{name.lower()}/{name}%5Bwght%5D.ttf", local, font_hash)
    source(f"{name.lower()}/OFL.txt", OUTPUT / f"{name}-OFL.txt", license_hash)

    variable = TTFont(local, recalcTimestamp=False)
    if name == "NotoSansSC":
        options = subset.Options()
        options.name_IDs = ["*"]
        options.name_languages = ["*"]
        subsetter = subset.Subsetter(options)
        subsetter.populate(unicodes=requested)
        subsetter.subset(variable)
    expected = set(variable.getBestCmap())
    for style, weight in WEIGHTS.items():
        font = instantiateVariableFont(variable, {"wght": weight}, updateFontNames=True)
        if name == "Geist":
            desktop_kerning(font)
        font.recalcTimestamp = False
        target = OUTPUT / f"{name}-{style}.ttf"
        font.save(target)
        with TTFont(target) as saved:
            if ("fvar" in saved or saved["OS/2"].usWeightClass != weight
                    or set(saved.getBestCmap()) != expected
                    or not all(saved["name"].getDebugName(i) for i in (0, 13, 14))):
                raise ValueError(f"Invalid static font: {target}")
        print(f"{target.name}: {len(expected)} characters, {target.stat().st_size} bytes")
    return expected


if __name__ == "__main__":
    CACHE.mkdir(exist_ok=True, parents=True)
    OUTPUT.mkdir(exist_ok=True, parents=True)
    requested = repertoire()
    supported = set()
    for family in SOURCES:
        supported.update(build(family, requested))
    missing = sorted(c for c in requested - supported if chr(c).isprintable())
    if missing:
        print("System fallback required for", " ".join(f"U+{c:04X}" for c in missing))
