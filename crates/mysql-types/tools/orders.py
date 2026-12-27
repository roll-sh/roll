#!/usr/bin/env python3
"""Asks a MySQL server how each collation of utf8mb4 and utf8mb3 orders tests/orders/words.txt.

    orders.py HOST PORT NAMES > tests/orders/orders.txt     NAMES: a file with a collation in each line
    orders.py words > tests/orders/words.txt                makes the words, always the same ones

A line is a collation, and the MD5 of: the words' numbers in its order; their WEIGHT_STRINGs; for each word and
the part beside it whether they are equal, LIKE '%part%', LOCATE and REPLACE; UPPER and LOWER of the words.
`·` stands for a space.
"""
import os, random, re, sys, unicodedata

HERE = os.path.dirname(os.path.abspath(__file__))

def words():
    d = random.Random(20261227)
    # Every letter that a rule names, what is made of them, and what may be one letter in some language.
    rules = "".join(l.split("&", 1)[1] for l in open(f"{HERE}/languages.txt", encoding="utf-8") if re.match(r"\d", l))
    own = sorted({c for c in rules if c.isalpha() and ord(c) > 127} | set("āčģķļņŗšžčřĉĝĥĵŝŭőűơưăâêôđðþæœøłıİñçğşțșțëéèíýúůďťňľŕ" "ĀČĢĶĻŅŠŽŘĈĜĤĴŜŬŐŰƠƯĂÂÊÔĐÐÞÆŒØŁÑÇĞŞȚȘËÉÈÍÝÚŮĎŤŇĽŔ"))
    made = [c for c in map(chr, range(0xC0, 0x250)) if unicodedata.normalize("NFD", c)[0].isascii()] + list("ḈḉỚớẤấẬậṦṧẞ")
    several = ["ch", "Ch", "CH", "cH", "ll", "Ll", "LL", "aa", "Aa", "AA", "ae", "Ae", "oe", "ue", "ss", "ß", "cs", "dz", "dzs", "Dzs", "ddzs", "gy", "ggy", "ly", "ny", "sz", "ssz", "ty", "zs", "lj", "Lj", "nj", "NJ", "dž", "Dž", "ǆ", "ǉ", "ǌ", "ij", "th"]
    others = list("жЖяёйіґ" "αΩσς" "אב" "كيىة" "ක" "中文字" "かカがガヽー" "한") + ["\u0301", "\u0303", "\u0308", "\u030a", "\u0327", "n\u0303", "a\u0308", "o\u0323\u0302", "\u200d", "\t", "!", "-", "_", ".", "'", "0", "1", "10", "9", "½", "²"]
    plain = list("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ")
    def piece():
        return d.choice(d.choices([plain, own, made, several, others, [" "]], [30, 30, 12, 14, 8, 6])[0])
    def like(c):
        """The letter otherwise: in the other case, without its accent, or as it is."""
        return d.choice([c, c, c.swapcase() if len(c.swapcase()) == len(c) else c, unicodedata.normalize("NFD", c)[0]])
    seen, out = set(), []
    for x in plain + own + made + several + others + [a + b for a in "aczdhilnosuyz" for b in plain[:26]]:
        out.append(x)
    while len(out) < 3000:
        out.append("".join(piece() for _ in range(d.randint(1, 6))))
    for w in out:
        if w in seen:
            continue
        seen.add(w)
        a = d.randrange(len(w))
        part = "".join(like(c) for c in w[a:a + d.randint(1, 3)])
        print(f"{w}\t{part}".replace("\t\t", "\t").replace(" ", "·") if "\t" not in w else f"{w.replace(chr(9), '·')}\t{part.replace(chr(9), '·')}".replace(" ", "·"))

def ask():
    host, port, names = sys.argv[1:]
    names = open(names).read().split()
    sys.path.insert(0, HERE)
    argv, sys.argv = sys.argv, ["record", host, port]
    import record
    sys.argv = argv
    c = record.Client(host, int(port))
    def q(sql):
        r = c.query(sql.encode())
        if len(r) == 3 and isinstance(r[0], int):
            raise SystemExit(f"{r}: {sql[:200]}")
        return r[1]
    for s in ("SET NAMES utf8mb4", "SET SESSION group_concat_max_len = 100000000, sql_mode = ''", "DROP DATABASE IF EXISTS orders", "CREATE DATABASE orders", "USE orders"):
        q(s)
    lit = lambda s: "'" + s.replace("·", " ").replace("\\", "\\\\").replace("'", "''") + "'"
    lines = [l.rstrip("\n").split("\t") for l in open(f"{HERE}/../tests/orders/words.txt", encoding="utf-8")]
    for set_ in ("utf8mb4", "utf8mb3"):
        q(f"CREATE TABLE {set_} (id INT PRIMARY KEY, w VARCHAR(40), p VARCHAR(20)) CHARSET {set_} COLLATE {set_}_bin")
        for i in range(0, len(lines), 1000):
            q(f"INSERT INTO {set_} VALUES " + ",".join(f"({i + n}, {lit(w)}, {lit(p)})" for n, (w, p) in enumerate(lines[i:i + 1000])))
    for n in names:
        t, w, p = n.split("_")[0], f"w COLLATE {n}", f"p COLLATE {n}"
        like = f"CONCAT('%', REPLACE(REPLACE(p, '%', ''), '_', ''), '%') COLLATE {n}"
        row = q(f"""SELECT MD5(GROUP_CONCAT(id ORDER BY {w}, id)), MD5(GROUP_CONCAT(HEX(WEIGHT_STRING({w})) ORDER BY id)),
            MD5(GROUP_CONCAT(CONCAT({w} = {p}, w LIKE {like}, LOCATE(p, {w}), HEX(REPLACE({w}, p, '.'))) ORDER BY id)),
            MD5(GROUP_CONCAT(CONCAT(HEX(UPPER({w})), ':', HEX(LOWER({w}))) ORDER BY id)) FROM {t}""")[0]
        print(n, *(x.decode() for x in row), flush=True)
    q("DROP DATABASE orders")

words() if sys.argv[1:] == ["words"] else ask()
