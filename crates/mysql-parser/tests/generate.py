"""Statements nobody thought of, for tests/server.rs's `generated`:

    python3 -I generate.py <corpus directory> <output directory> <seed> <how many>
    python3 -I ask.py <output directory>/statements.sql <output directory>/views.sql

statements.sql: the corpus with a token taken away, doubled, changed or swapped. views.sql: expressions
of every operator over the tables ask.py makes; what the server prints of them shows how it read them.
"""
import glob, os, random, re, sys

TOKEN = re.compile(r"""'(?:[^'\\]|\\.|'')*'|"[^"]*"|`[^`]*`|/\*.*?\*/|@{0,2}[\w$]+|:=|<=>|<=|>=|<>|!=|->>?|\|\||&&|<<|>>|\s+|.""", re.S)
INFIX = """= <=> <> != < <= > >= + - * / % DIV MOD | & ^ << >> AND OR XOR && ||""".split() + ["AND", "OR", "=", "+", "-"]
ATOMS = ["a", "b", "c", "d", "1", "2.5", "'x'", "NULL", "TRUE", "t.id", "now()", "(SELECT 1)", "1e2", "x'41'", "b"]


# The server prints no parentheses around these, so what it made of them doesn't show within others.
QUERIES = ["{e} {no}IN (SELECT id FROM t)", "{e} >= ANY (SELECT id FROM t)", "{e} < ALL (SELECT id FROM t)"]


def expression(r, depth):
    if depth == 0 or r.random() < 0.12:
        return r.choice(ATOMS)
    e = lambda: expression(r, depth - 1)
    p = lambda: "(" + e() + ")"
    no = r.choice(["", "", "NOT "])
    return r.choice([
        lambda: f"{e()} {r.choice(INFIX)} {e()}", lambda: f"{e()} {r.choice(INFIX)} {e()}", lambda: f"{e()} {r.choice(INFIX)} {e()}",
        lambda: f"{e()} {r.choice(INFIX)} {e()}", p, lambda: f"NOT {e()}", lambda: f"{r.choice('!-~+')} {e()}",
        lambda: f"{e()} IS {no}{r.choice(['NULL', 'TRUE', 'FALSE', 'UNKNOWN'])}",
        lambda: f"{e()} {no}IN ({e()}, {e()})", lambda: f"{e()} {no}IN ({e()})", lambda: f"{e()} {no}LIKE {e()}",
        lambda: f"{e()} {no}BETWEEN {e()} AND {e()}", lambda: f"{e()} {no}REGEXP {e()}", lambda: f"BINARY {e()}",
        lambda: f"{e()} COLLATE utf8mb4_bin", lambda: f"{e()} {r.choice('+-')} INTERVAL {e()} DAY",
        lambda: f"INTERVAL {e()} HOUR + {e()}", lambda: f"{e()} SOUNDS LIKE {e()}", lambda: f"concat({e()}, {e()})",
        lambda: f"if({e()}, {e()}, {e()})", lambda: f"CASE {e()} WHEN {e()} THEN {e()} ELSE {e()} END",
        lambda: f"CASE WHEN {e()} THEN {e()} END", lambda: f"cast({e()} AS SIGNED)",
        lambda: "(" + r.choice(QUERIES).format(e=e(), no=no) + ")" if r.random() < 0.1 else e(), lambda: f"coalesce({e()})",
        lambda: f"EXISTS (SELECT 1 FROM t WHERE {e()})", lambda: f"({e()}, {e()}) = ({e()}, {e()})",
    ])()


def changed(r, sql, words):
    parts = TOKEN.findall(sql)
    at = [i for i, part in enumerate(parts) if part.strip()]
    if not at:
        return sql
    i, j = r.choice(at), r.choice(at)
    way = r.randrange(6)
    if way == 0:
        parts[i] = ""
    elif way == 1:
        parts[i] += " " + parts[i]
    elif way == 2:
        parts[i], parts[j] = parts[j], parts[i]
    elif way == 3:
        parts[i] = r.choice(words)
    elif way == 4:
        parts[i] += " " + r.choice(words)
    else:
        parts = parts[:i]
    return "".join(parts)


def main():
    corpus, out, seed, count = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
    r = random.Random(seed)
    statements = []
    for path in sorted(glob.glob(os.path.join(corpus, "*.sql"))):
        if not path.endswith("modes.sql"):
            statements += open(path).read().removesuffix("\n").split("\n--;\n")
    words = sorted({w for s in statements for w in TOKEN.findall(s) if w.strip()})
    # `--` at a line's start would be ask.py's own; comments of a line hide what follows them.
    good = lambda s: s.strip() and "--" not in s and "#" not in s
    made = filter(good, (changed(r, r.choice(statements), words) for _ in range(count)))
    open(os.path.join(out, "statements.sql"), "w").write("\n--;\n".join(dict.fromkeys(made)) + "\n")
    views = (f"SELECT {expression(r, r.randint(1, 3))} FROM t" if r.random() < 0.7 else f"SELECT a FROM t WHERE {expression(r, r.randint(1, 3))}" for _ in range(count))
    open(os.path.join(out, "views.sql"), "w").write("\n--;\n".join(dict.fromkeys(v for v in views if len(v) < 400)) + "\n")


if __name__ == "__main__":
    main()
