"""Japanese and Chinese for languages.py: orders with a list of tens of thousands of characters, whose rules are read
from CLDR 33.1 itself (common/collation/ja.xml, `private-kana` and `standard`; zh.xml, `private-pinyin` and `pinyin`;
licence Unicode-3.0). That release has the list a MySQL 8.4.13 has, to the last character.

Both put their own script in front of others, so all other weights move (`MOVES`): primary weights from, to; by how
much; and one that comes before each of them, or 0.
"""
import re, unicodedata, zipfile

def cldr(path, file, kind):
    """One collation's rules without their comments."""
    t = zipfile.ZipFile(path).read(f"common/collation/{file}.xml").decode()
    a = re.search(rf"<collation type=['\"]{kind}['\"]>", t).start()
    return re.sub(r"(?m)(^|\s)#.*$", "", re.search(r"<!\[CDATA\[(.*?)\]\]>", t[a:t.index("</collation>", a)], re.S)[1])

# A character, quoted or escaped or as it is, and more of them.
PART = r"(?:'[^']*'|\\.|[^<&=\s/|\[\\'])+"
TOKEN = re.compile(rf"\s*(?:(\[(?:strength|reorder|import)[^\]]*\])|&(\[before (\d)\])?\s*(\[last regular\]|{PART})|(<{{1,4}}\*?|=\*?)\s*({PART})(?:\|({PART}))?(?:/({PART}))?)")
def plain(s):
    """Without its quotation marks (two of them are one), `\\u3000` as the character."""
    s = s and re.sub(r"\\u([0-9A-Fa-f]{4})", lambda m: chr(int(m[1], 16)), s)
    return s and ("'" if s == "''" else re.sub(r"\\(.)", r"\1", s.replace("'", "")))

# The first weight of the list; of the letters that are put behind another one's.
FIRST = {"zh": 0x1C47, "ja": 0x54A4}
NEW = {"zh": 0xF644, "ja": 0x54A4}
# Chinese: the list takes the place of Latin's `a` and what follows it, which goes on behind the list, and so do the
# ideographs that aren't in it. Japanese: Latin, kana, the list, and then all others, each behind FB86.
BEHIND = 0x1C47 + 41336
MOVES = {
    "zh": [(0x1C47, 0x54A3, BEHIND + 5 - 0x1C47, 0), (0xFB00, 0xFB00, 0xF621 - 0xFB00, 0), (0xFB40, 0xFB41, BEHIND - 0xFB40, 0), (0xFB80, 0xFB80, BEHIND + 2 - 0xFB80, 0), (0xFB84, 0xFB85, BEHIND + 3 - 0xFB84, 0), (0xFBC0, 0xFFFF, 0xF622 - 0xFBC0, 0)],
    "ja": [(0x3D5A, 0x3D8B, 0x1FB6 - 0x3D5A, 0), (0x1FB6, 0x3D59, 0, 0xFB86), (0x3D8C, 0x54A3, 0, 0xFB86)],
}
KINDS = {"zh": ("private-pinyin", "pinyin"), "ja": ("private-kana", "standard")}

class East:
    """`own`, `several`: as in languages.py; `run`: the list, and the weight of its first character."""
    version, upper = 900, False

    def __init__(self, name, more, base, nfd, cldr_zip):
        """`more`: rules behind CLDR's."""
        self.base, (self.nfd, self.classes) = base, nfd
        self.moves, self.new, self.kana = MOVES[name], NEW[name], name == "ja"
        self.own, self.several, self.run, self.known, self.place = {}, {}, (FIRST[name], []), 0, {}
        marks = []
        # Characters that are ideographs of the list in another form have those's weights in Chinese only.
        self.behind, self.named = {}, name == "zh"
        rules = "".join(cldr(cldr_zip, name, kind) for kind in KINDS[name]) + more
        at, ces, steps, listing, before = 0, None, None, False, 0
        rules = rules.strip()
        while at < len(rules):
            m = TOKEN.match(rules, at)
            assert m, ascii(rules[at:at + 60])
            at = m.end()
            if m[1]:
                continue
            if m[4]:
                listing, steps = m[4] == "[last regular]", [0, 0, 0]
                if not listing:
                    ces, before = list(self.text(plain(m[4]))), int(m[3] or 0)
                continue
            strength, s, behind, more = m[5], plain(m[6]), plain(m[7]), plain(m[8])
            if listing and strength == "<*":
                self.run[1].extend(self.spread(s))
                continue
            if listing and strength == "<" and len(s) == 1:
                self.run[1].append(s)
                continue
            if "\\uFDD0" in m[6] or "\ufdd0" in s:
                continue
            k = 0 if strength[0] == "=" or strength.startswith("<<<<") else len(strength.rstrip("*"))
            if k:
                steps[k - 1] += 1
                steps[k:] = [0] * (3 - k)
            p, q, t = steps
            extra = [(p and self.new + p, q and 0x115 + q, t and 0x20 + t)] if p or q or t else []
            # What is put right behind a character comes after what was put there already, as the server has it.
            if (p, q) == (0, 0) and strength == "<<<" and not behind and not more:
                there = self.behind.setdefault(tuple(ces), [])
                there.append(s)
                for n, x in enumerate(there):
                    self.put(x, ces + [(0, 0, 0x21 + n)])
                continue
            for one in self.spread(s) if strength.endswith("*") else [s]:
                ce = ces + (self.text(more) if more else [])
                if before:
                    # The last weight of that level is one less.
                    n = max(i for i, x in enumerate(ce) if x[before - 1])
                    ce[n] = tuple(w - (l == before - 1) for l, w in enumerate(ce[n]))
                ce += extra
                if behind:
                    marks.append((one, behind, ce))
                else:
                    self.put(one, ce)
        self.close()
        # A mark that makes the kana before it longer: that one has the weights it has in the end.
        for one, behind, ce in marks:
            self.put(one + behind, self.text(one) + ce)

    def weigh(self, ce):
        for first, last, by, before in self.moves:
            if first <= ce[0] <= last:
                return ([(before, 0, 0)] if before else []) + [(ce[0] + by & 0xFFFF, *ce[1:])]
        return [ce]

    @staticmethod
    def spread(s):
        """The characters of `<*一丁a-c`."""
        out, i = [], 0
        while i < len(s):
            if s[i] == "-" and out and i + 1 < len(s):
                out += map(chr, range(ord(out[-1]) + 1, ord(s[i + 1]) + 1)); i += 2
            else:
                out.append(s[i]); i += 1
        return out

    def put(self, s, ces):
        c = unicodedata.normalize("NFC", s)
        if len(c) == 1: self.own[ord(c)] = ces
        else: self.several[s] = ces

    def of(self, c):
        if c in self.own: return self.own[c]
        if self.known != len(self.run[1]):
            self.known = len(self.run[1]); self.place = {ord(x): i for i, x in enumerate(self.run[1])}
        return self.plain(c, self.named)

    def plain(self, c, named=False):
        """Without the character's own rules."""
        r = self.place.get(c)
        if r is not None: return [(self.run[0] + r, 0x20, 2)]
        out, its, n = [], self.base.get(c) or implicit(c), 0
        while n < len(its):
            # (The table has some as another ideograph, whose weight is computed there.)
            at = named and its[n][0] >= 0xFB40 and n + 1 < len(its) and self.place.get((its[n][0] & 0x3F) << 15 | its[n + 1][0] & 0x7FFF)
            if at is not None and at is not False:
                out.append((self.run[0] + at, *its[n][1:])); n += 2
                continue
            out += self.weigh(its[n]); n += 1
            if its[n - 1][0] >= 0xFB00 and n < len(its):
                out.append(its[n]); n += 1
        return out

    def text(self, s):
        out, at = [], 0
        while at < len(s):
            n = next((n for n in range(4, 1, -1) if len(s[at:at + n]) == n and s[at:at + n] in self.several), 1)
            out += self.several[s[at:at + n]] if n > 1 else self.of(ord(s[at])); at += n
        return out

    def close(self):
        tailored = {tuple(self.nfd.get(c, [c])): ces for c, ces in self.own.items()}
        firsts, made = {t[0] for t in tailored}, {}
        for c, d in self.nfd.items():
            if c in self.own or not (d[0] in firsts or any(x in self.own for x in d) or len(d) == 1 and self.named): continue
            found, rest = [d[0]], []
            for x in d[1:]:
                if not any(self.classes[r] >= self.classes[x] for r in rest) and tuple(found + [x]) in tailored: found.append(x)
                else: rest.append(x)
            made[c] = (tailored.get(tuple(found)) or [ce for x in found for ce in self.of(x)]) + [ce for x in rest for ce in self.of(x)]
        self.own.update(made)
        for c, its in self.base.items():
            if c not in self.own and c not in self.place and any(ce[0] >= 0xFB40 for ce in its):
                self.own[c] = self.of(c)

def implicit(c):
    """The weights of those the table hasn't got."""
    han = 0x4E00 <= c <= 0x9FD5 or c in (0xFA0E, 0xFA0F, 0xFA11, 0xFA13, 0xFA14, 0xFA1F, 0xFA21, 0xFA23, 0xFA24, 0xFA27, 0xFA28, 0xFA29)
    ext = any(a <= c <= b for a, b in ((0x3400, 0x4DB5), (0x20000, 0x2A6D6), (0x2A700, 0x2B734), (0x2B740, 0x2B81D), (0x2B820, 0x2CEA1)))
    if 0x17000 <= c <= 0x18AFF: return [(0xFB00, 0x20, 2), (0x8000 | c - 0x17000, 0, 0)]
    return [((0xFB40 if han else 0xFB80 if ext else 0xFBC0) + (c >> 15), 0x20, 2), (0x8000 | c & 0x7FFF, 0, 0)]
