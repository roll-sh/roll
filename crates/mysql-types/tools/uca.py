#!/usr/bin/env python3
"""Makes src/data/*.z from Unicode's own files (https://www.unicode.org/Public, licence Unicode-3.0).

    uca.py <directory with allkeys-4.0.0.txt, allkeys-5.2.0.txt, allkeys-9.0.0.txt, UnicodeData-3.0.0.txt,
            UnicodeData-5.2.0.txt, UnicodeData-9.0.0.txt and bytes.txt> <out> [one of the files to make]

and the tables of 8-bit character sets from bytes.txt: what a MySQL server answered to
tools/bytes.sh.

Collation tables, zlib-compressed, little-endian: u32 entries, then for each: u32 code
point, u8 collation elements, (u16 primary, u16 secondary, u8 tertiary) each. Case data:
u32 entries, then eight u32 each: the code point, upper and lower case in Unicode 9.0, in 3.0 and in 5.2, and
general_ci's weight.

8-bit sets: u8 sets, then for each: u8 length, name, 256 u16 characters (0xffff: none), 256 upper and
256 lower case bytes; u8 collations, then for each: u16 id, u8 length, name, u8 its set, u8 whether
it's the set's default, 256 weights.
"""
import re, struct, sys, zlib

src, out, *only = sys.argv[1:]

def allkeys(name):
    entries = []
    for line in open(f"{src}/{name}", encoding="utf-8"):
        line = line.split("#")[0].split("%")[0].strip()
        if not line or line.startswith("@"):
            continue
        cps, ces = line.split(";")
        if len(cps.split()) > 1:
            continue  # MySQL's collations know no contractions
        cp = int(cps, 16)
        ces = [tuple(int(w, 16) for w in m.split(".")[:3]) for m in re.findall(r"\[[.*]([0-9A-F.]+)\]", ces)]
        entries.append((cp, ces))
    entries.sort()
    b = struct.pack("<I", len(entries))
    for cp, ces in entries:
        b += struct.pack("<IB", cp, len(ces)) + b"".join(struct.pack("<HHB", *ce) for ce in ces)
    return b

def unicode_data(version):
    rows = {}
    for line in open(f"{src}/UnicodeData-{version}.txt", encoding="latin-1"):
        f = line.rstrip("\n").split(";")
        if len(f) > 13:
            rows[int(f[0], 16)] = f
    return rows

def case_data():
    new, middle, old = unicode_data("9.0.0"), unicode_data("5.2.0"), unicode_data("3.0.0")
    up = lambda rows, c: int(rows[c][12] or rows[c][0], 16) if c in rows else c
    low = lambda rows, c: int(rows[c][13] or rows[c][0], 16) if c in rows else c

    def general(c):
        """general_ci: upper case without accents, for Latin, Greek and Cyrillic (Unicode 3.0)."""
        special = {0xDF: 0x53, 0x419: 0x419, 0x439: 0x419}
        if c in special:
            return special[c]
        b = c
        while (b < 0x600 or 0x1E00 <= b < 0x2000) and b in old:
            parts = old[b][5].split()
            if len(parts) != 2 or parts[0][0] == "<" or not old[int(parts[0], 16)][2].startswith("L"):
                break
            b = int(parts[0], 16)
        return up(old, b)

    b, n = b"", 0
    for c in sorted(new):
        row = (up(new, c), low(new, c), up(old, c), low(old, c), up(middle, c), low(middle, c), general(c))
        if any(v != c for v in row):
            b += struct.pack("<8I", c, *row)
            n += 1
    return struct.pack("<I", n) + b

def bytes_data():
    chars, upper, lower, collations = {}, {}, {}, []
    for line in open(f"{src}/bytes.txt"):
        f = line.rstrip("\n").split(" ")
        if f[0] == "collation":
            collations.append((f[1], int(f[2]), f[3], f[4].split(",")))
        elif f[0] in ("chars", "upper", "lower"):
            {"chars": chars, "upper": upper, "lower": lower}[f[0]][f[1]] = f[2].split(",")
    # swe7 isn't ASCII in its first half; tis620's and german2's order looks at more than a character.
    names = sorted(set(chars) - {"swe7", "tis620"})
    text = lambda t: struct.pack("<B", len(t)) + t.encode()
    b = struct.pack("<B", len(names))
    for n in names:
        table = [int(x, 16) for x in chars[n]]
        table = [0xFFFF if i > 127 and c in (0, 0x3F) else c for i, c in enumerate(table)]
        b += text(n) + struct.pack("<256H", *table)
        b += bytes(int(x, 16) for x in upper[n]) + bytes(int(x, 16) for x in lower[n])
    kept = [c for c in collations if c[2] in names and all(len(w) == 2 for w in c[3])]
    b += struct.pack("<B", len(kept))
    for name, id, cs, weights in kept:
        default = name == DEFAULTS.get(cs, cs + "_general_ci")
        b += struct.pack("<H", id) + text(name) + struct.pack("<BB", names.index(cs), default)
        b += bytes(int(x, 16) for x in weights)
    return b

DEFAULTS = {"dec8": "dec8_swedish_ci", "hp8": "hp8_english_ci", "latin1": "latin1_swedish_ci", "latin5": "latin5_turkish_ci"}

for name, make in [("uca400", lambda: allkeys("allkeys-4.0.0.txt")), ("uca520", lambda: allkeys("allkeys-5.2.0.txt")),
                   ("uca900", lambda: allkeys("allkeys-9.0.0.txt")), ("case", case_data), ("bytes", bytes_data)]:
    if only and name not in only:
        continue
    data = make()
    z = zlib.compress(data, 9)
    open(f"{out}/{name}.z", "wb").write(z)
    print(name, len(data), len(z))
