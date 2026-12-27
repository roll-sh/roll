#!/usr/bin/env python3
"""Makes src/data/languages.z from tools/languages.txt, src/data/uca*.z and Unicode's UnicodeData-9.0.0.txt, and
src/data/ja.z and zh.z from CLDR 33.1's core.zip (east.py): their lists of characters, UTF-16, little-endian.

    languages.py <UnicodeData-9.0.0.txt> <core.zip> [tailor.json]

zlib-compressed, little-endian: u8 languages, then for each: u8 length, name, u16 base (400, 900), u16 and
u16 its collations' numbers, u8 flags (1: upper case comes first, 2: a fourth level tells the kana apart), u16 the first weight of its
list or 0, u8 moves of primary weights (u16 from, u16 to, u16 by, u16 one before it or 0), u16 characters it changes, by code point, then for each: u32 code point, u8 collation elements, (u16, u16, u16) each;
u16 letters of several characters, for each: u8 characters, a u32 each, and its elements the same way. The bytes
from the flags on are counted in front of them, u32.

With tailor.json, what a server answered (WEIGHT_STRING of each character, of those that aren't as in the base
table), every weight is compared with it.
"""
import json, os, re, struct, sys, zlib
import east

HERE = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.join(HERE, "../src/data")

def table(name):
    b, out, at = zlib.decompress(open(f"{DATA}/{name}", "rb").read()), {}, 4
    for _ in range(struct.unpack_from("<I", b)[0]):
        cp, n = struct.unpack_from("<IB", b, at)
        at += 5
        out[cp] = [struct.unpack_from("<HHB", b, at + 5 * i) for i in range(n)][:8]
        at += 5 * n
    return out

BASE = {400: table("uca400.z"), 900: table("uca900.z")}

def decompositions(path):
    """Of each composed character what it is made of, and of each accent its class."""
    one, classes = {}, {}
    for line in open(path, encoding="latin-1"):
        f = line.split(";")
        classes[int(f[0], 16)] = int(f[3])
        if f[5] and not f[5].startswith("<"):
            one[int(f[0], 16)] = [int(x, 16) for x in f[5].split()]
    def full(c):
        return [d for x in one[c] for d in full(x)] if c in one else [c]
    return {c: full(c) for c in one}, classes

RULE = re.compile(r"\s*(?:(&)(\[before 1\])?([^<&\[\s]+|\[[0-9A-F]{4}\])|(<{1,3}|=)([^<&/=\s]+)(?:/([^<&\s]+))?)")

class Language:
    def __init__(self, version, rules, nfd):
        self.version, self.base, self.own, self.several = version, BASE[version], {}, {}
        rules = self.reorder(rules.strip())
        at = 0
        while rules[at:].strip():
            m = RULE.match(rules, at)
            assert m, rules[at:]
            at = m.end()
            if m[1]:
                self.reset(m[3], bool(m[2]))
            else:
                self.relate(0 if m[4] == "=" else len(m[4]), m[5], m[6] or "")
        if version == 900:
            self.close(*nfd)

    def reorder(self, rules):
        """`[reorder Cyrl]`: that script comes before all others, or after those that are named before it."""
        self.moves, self.upper = [], False
        if rules.startswith("[caseFirst upper]"):
            self.upper = True
            self.base = {c: [first_case(ce, case_of(ce[2])) for ce in ces] for c, ces in self.base.items()}
            return rules[len("[caseFirst upper]"):]
        m = re.match(r"\[reorder (Latn )?Cyrl( Mong)?\]", rules)
        if m:
            # A script begins behind the last weight of the one before it.
            known = sorted({ce[0] for ces in self.base.values() for ce in ces})
            begins = lambda c: known[known.index(self.base[ord(c)][0][0]) - 1] + 1
            to, script, end = begins("α" if m[1] else "a"), begins("а"), begins("ⰰ")
            self.moves = [(to, script - 1, end - script, 0), (script, end - 1, to - script, 0)]
            by = lambda p: next((m[2] for m in self.moves if m[0] <= p <= m[1]), 0)
            self.base = {c: [(ce[0] + by(ce[0]), *ce[1:]) for ce in ces] for c, ces in self.base.items()}
            rules = rules[m.end():]
        return rules

    def of(self, c):
        return self.own.get(c) or self.base[c]

    def text(self, s):
        """A text's elements, the longest letters first."""
        out, at = [], 0
        while at < len(s):
            n = next((n for n in range(4, 1, -1) if s[at:at + n] in self.several and len(s[at:at + n]) == n), 1)
            out += self.several[s[at:at + n]] if n > 1 else self.of(ord(s[at]))
            at += n
        return out

    def reset(self, s, before):
        # (`&[1348]` is behind that weight, whatever has it.)
        self.ces = [(int(s[1:5], 16), 0x20, 2)] if re.fullmatch(r"\[....\]", s) else self.text(s)
        if before:
            self.ces = [(self.ces[0][0] - 1, 0x20, self.ces[0][2])]
        self.steps = [0, 0, 0]

    def relate(self, strength, s, more):
        if strength:
            self.steps[strength - 1] += 1
            self.steps[strength:] = [0] * (3 - strength)
        p, q, t = self.steps
        if self.version == 900:
            extra = (p and 0x54A4 + p, q and 0x115 + q, t and 0x20 + t)
            more = self.text(more)
            if self.upper:
                # As the server has it: `þ/h` has the third weight of `t` alone.
                more = [(*ce[:2], 0) for ce in more]
            self.put(s, self.ces + more + [extra])
        else:
            last = self.ces[-1]
            self.put(s, self.ces[:-1] + [(last[0] + p, last[1], last[2])])

    def put(self, s, ces):
        if self.upper:
            case = 1 if s.isupper() else 3 if s == s.lower() else 2
            ces = [first_case((*ce[:2], ce[2] & 0xFF), case) for ce in ces]
        if len(s) == 1:
            self.own[ord(s)] = ces
        else:
            self.several[s] = ces

    def close(self, nfd, classes):
        """What is made of a changed character and more accents is it and those, also when one of them stands
        between its letter and its own accent."""
        tailored = {tuple(nfd.get(c, [c])): ces for c, ces in self.own.items()}
        made = {}
        for c, d in nfd.items():
            if c in self.own or not any(x in self.own or x == t[0] for x in d for t in tailored):
                continue
            found, rest = [d[0]], []
            for x in d[1:]:
                blocked = any(classes[r] >= classes[x] for r in rest)
                if not blocked and tuple(found + [x]) in tailored:
                    found.append(x)
                else:
                    rest.append(x)
            changed = tailored.get(tuple(found)) or [ce for x in found for ce in self.of(x)]
            more = [ce for x in rest for ce in self.of(x)]
            if self.upper and tuple(found) in tailored:
                # The accents behind a capital letter of the language's own are capital, too.
                more = [first_case((*ce[:2], ce[2] & 0xFF), changed[0][2] >> 8) for ce in more]
            made[c] = changed + more
        self.own.update(made)

def case_of(tertiary):
    """1 for the weights of capital letters, 3 for all others."""
    return 1 if tertiary in (8, 9, 10, 11, 12, 14, 17, 18, 29) else 3

def first_case(ce, case):
    return (*ce[:2], ce[2] and ce[2] | case << 8)

def weights(ces, levels):
    return "0000".join("".join("%04X" % ce[l] for ce in ces if ce[l]) for l in range(levels))

# What the server was asked of (tailor.json).
ASKED = {c for r in (range(0x20, 0xD800), range(0xE000, 0xFFFF), range(0x10000, 0x10FFF), range(0x1B000, 0x1B300), range(0x1F100, 0x1F200)) for c in r} - {0x27, 0x5C}

def compare_all(l, theirs, base):
    """Characters whose weights aren't the server's: the lists, the tables, and what is computed."""
    asked = ASKED - set(range(0xAC00, 0xD7B0)) | set(range(0x20000, 0x2FA20))
    of = lambda c: base.get(c) or east.implicit(c)
    return {c: (theirs.get(c) or weights(of(c), 3), weights(l.of(c), 3)) for c in asked if weights(l.of(c), 3) != (theirs.get(c) or weights(of(c), 3))}

def main():
    nfd = decompositions(sys.argv[1])
    said = json.load(open(sys.argv[3])) if len(sys.argv) > 3 else None
    lists = {}
    out, n, wrong = b"", 0, 0
    for line in open(f"{HERE}/languages.txt", encoding="utf-8"):
        line = line.split("#")[0].strip()
        if not line:
            continue
        version, name, one, two, rules = line.split(None, 4)
        first = 0
        if rules.startswith("CLDR"):
            l = east.East(name, rules[4:], BASE[900], nfd, sys.argv[2])
            own = {c: ces for c, ces in l.own.items() if weights(ces, 3) != weights(l.plain(c), 3)}
            first, lists[name] = l.run[0], "".join(l.run[1])
        else:
            l = Language(int(version), rules, nfd)
            base = l.base
            own = {c: ces for c, ces in l.own.items() if weights(ces, 3) != weights(base.get(c, []), 3)} if l.version == 900 else {c: ces for c, ces in l.own.items() if weights(ces, 1) != weights(base[c], 1)}
        head = struct.pack("<B", len(name)) + name.encode() + struct.pack("<HHH", l.version, int(one), int(two))
        rest = struct.pack("<BHB", l.upper | getattr(l, "kana", False) << 1, first, len(l.moves))
        rest += b"".join(struct.pack("<HHHH", a, b, by & 0xFFFF, before) for a, b, by, before in l.moves) + struct.pack("<H", len(own))
        for c in sorted(own):
            rest += struct.pack("<IB", c, len(own[c])) + b"".join(struct.pack("<HHH", *ce) for ce in own[c])
        rest += struct.pack("<H", len(l.several))
        for s, ces in sorted(l.several.items()):
            rest += struct.pack(f"<B{len(s)}IB", len(s), *map(ord, s), len(ces)) + b"".join(struct.pack("<HHH", *ce) for ce in ces)
        out += head + struct.pack("<I", len(rest)) + rest
        n += 1
        if said and first:
            full = f"utf8mb4_{name}_0900_as_cs"
            bad = compare_all(l, {int(c): w for c, w, _ in said["single"][full]}, BASE[900])
            print(f"{full}: {len(l.run[1])} characters in its list, {len(bad)} other than the server's", *(f"U+{c:04X} server {a} here {b};" for c, (a, b) in list(bad.items())[:9]))
            wrong += len(bad)
        elif said:
            full = f"utf8mb4_{name}_ci" if l.version == 400 else f"utf8mb4_{name}_0900_as_cs"
            theirs = {int(c): w for c, w, _ in said["single"][full]}
            if l.upper:
                # Those the table hasn't got (Han, Hangul) have weights that are computed: only the third are others.
                def moved(b):
                    groups = [int(b[i:i + 4], 16) for i in range(0, len(b), 4)]
                    third = len(groups) - groups[::-1].index(0)
                    return "".join("%04X" % (first_case((0, 0, t), case_of(t))[2] if n >= third else t) for n, t in enumerate(groups))
                theirs = {int(c): w for c, w, b in said["single"][full] if int(c) in l.base or w != moved(b)}
            levels, plain = 1 if l.version == 400 else 3, BASE[l.version]
            ours = {c: weights(l.of(c), levels) for c in l.base.keys() | own.keys() if weights(l.of(c), levels) != weights(plain.get(c, []), levels) and (c in theirs or c in ASKED)}
            bad = [c for c in sorted(theirs.keys() | ours.keys()) if theirs.get(c) != ours.get(c)]
            print(f"{full}: {len(theirs)} characters, {len(bad)} other than the server's")
            for c in bad[:12]:
                print(f"    {chr(c)} U+{c:04X}  server {theirs.get(c)}  here {ours.get(c)}")
            # Pairs and triples of ASCII letters: all of them were asked, those that are the sum of their parts left out.
            whole = {s: w[0] for s, *w in said["pair"][full] + said["triple"][full]}
            several = {s: weights(ces, 1 if l.version == 400 or len(s) == 3 else 3) for s, ces in l.several.items() if s.isascii() and (len(s) == 2 or s.islower() and len(s) == 3)}
            odd = [s for s in sorted(whole.keys() | several.keys()) if whole.get(s) != several.get(s)]
            if whole or several:
                print(f"    {len(whole)} pairs and triples, {len(odd)} other", *(f"{s}: {whole.get(s)} here {several.get(s)};" for s in odd[:9]))
            wrong += len(bad) + len(odd)
    if wrong:
        raise SystemExit(f"{wrong} differ: nothing written")
    open(f"{DATA}/languages.z", "wb").write(zlib.compress(struct.pack("<B", n) + out, 9))
    for name, text in lists.items():
        open(f"{DATA}/{name}.z", "wb").write(zlib.compress(text.encode("utf-16-le"), 9))

main()
