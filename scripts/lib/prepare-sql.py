#!/usr/bin/env python3
"""Every statement written out in the crates on code-sql, prepared by Postgres on the schemas that
their tests left there: what SQLite takes and Postgres refuses (a placeholder in a CASE is text to
it) shows even where no test runs the statement. For scripts/test-stores.sh.

  PSQL='psql postgres://…' scripts/lib/prepare-sql.py <crate>…

Not prepared: statements put together at run time (counted), and those of a file's unit tests.
"""

import os
import re
import shlex
import subprocess
import sys

STRING = re.compile(r'r(#*)"(.*?)"\1|"((?:[^"\\]|\\.)*)"', re.S)
CONST = re.compile(r'\b(?:const|static)\s+([A-Z_][A-Z0-9_]*)\s*:[^=]*=\s*(?:r(#*)"(.*?)"\2|"((?:[^"\\]|\\.)*)")\s*;', re.S)
STATEMENT = re.compile(r"\s*(SELECT|INSERT|UPDATE|DELETE|WITH)\b")
TABLE = re.compile(r"CREATE TABLE IF NOT EXISTS (?:\w+\.)?(\w+)")
# A statement's beginning, which goes on where it's used: `… WHERE`, `… WHERE id`, `INSERT INTO t (a, b)`.
UNFINISHED = re.compile(r"(\b(WHERE|AND|OR|SET|BY|IN|VALUES|SELECT|FROM|ON)|\b(WHERE|AND)\s+[\w.]+|[,(=]|^\s*INSERT\s[^()]*\([^()]*\))\s*$", re.I)
TESTS = re.compile(r"#\[cfg\(test\)\]\n(?:#\[[^\n]*\]\n)*(?:pub(?:\(crate\))? )?mod \w+ \{")
# A column of an earlier release: what speaks of it runs only where it's there.
EARLIER = re.compile(r'has_column\([^)]*"(\w+)"\)')
PSQL = shlex.split(os.environ["PSQL"]) + ["-X", "-q", "-At"]


def text(raw, escaped):
    if raw is not None:
        return raw
    s = re.sub(r"\\\r?\n\s*", "", escaped)
    for a, b in (("\\n", "\n"), ("\\t", "\t"), ('\\"', '"'), ("\\'", "'"), ("\\\\", "\\")):
        s = s.replace(a, b)
    return s


def translated(sql):
    """As code-sql's `pg_sql`: numbered placeholders, and INSERT OR IGNORE."""
    last = 0

    def number(m):
        nonlocal last
        n = int(m.group(1)) if m.group(1) else last + 1
        last = max(last, n)
        return f"${n}"

    parts = re.split(r"('(?:[^']|'')*'|\"[^\"]*\"|--[^\n]*)", sql)
    sql = "".join(p if i % 2 else re.sub(r"\?(\d*)", number, p) for i, p in enumerate(parts))
    if re.match(r"\s*INSERT\s+OR\s+IGNORE\b", sql):
        sql = re.sub(r"INSERT\s+OR\s+IGNORE", "INSERT", sql, count=1) + " ON CONFLICT DO NOTHING"
    return sql


def statements(crate):
    """`(file:line, statement)` of a crate, the statement None when it's put together at run time; and its tables."""
    files = subprocess.run(["git", "ls-files", f"crates/{crate}/src"], capture_output=True, text=True, check=True).stdout.split()
    source = {f: open(f).read() for f in files if f.endswith(".rs")}
    # (A file that speaks to SQLite itself is no store of the fleet's.)
    source = {f: s for f, s in source.items() if "rusqlite" not in s or "code_sql" in s}
    consts = {}
    for s in source.values():
        for m in CONST.finditer(s):
            consts.setdefault(m.group(1), set()).add(text(m.group(3), m.group(4)))
    found, tables, earlier = [], set(), set()
    for f, s in source.items():
        tables.update(TABLE.findall(s))
        earlier.update(EARLIER.findall(s))
        own = {m.group(1): text(m.group(3), m.group(4)) for m in CONST.finditer(s)}
        tests = TESTS.search(s)
        for m in STRING.finditer(s[: tests.start()] if tests else s):
            q = text(m.group(2), m.group(3))
            # (Backticks are another database's.)
            if q is None or "`" in q or not STATEMENT.match(q) or not re.search(r"\b(FROM|INTO|SET)\b", q):
                continue
            at = f"{f}:{s.count(chr(10), 0, m.start()) + 1}"

            def named(k):
                known = [own[k.group(1)]] if k.group(1) in own else list(consts.get(k.group(1), ()))
                return known[0] if len(known) == 1 else k.group(0)

            for _ in range(3):
                q = re.sub(r"\{([A-Z_][A-Z0-9_]*)\}", named, q)
            if re.search(r"\{[^}\s]*\}", q) or UNFINISHED.search(q):
                found.append((at, None))
                continue
            q = translated(q).strip().rstrip(";").strip()
            one = ";" not in re.sub(r"'(?:[^']|'')*'", "", q)
            found.append((at, q if one else None))
    return found, tables, earlier


def schemas():
    """The tables of each schema a test made."""
    rows = subprocess.run(PSQL + ["-c", r"SELECT schemaname, tablename FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')"], capture_output=True, text=True, check=True).stdout
    out = {}
    for row in rows.splitlines():
        schema, table = row.split("|")
        out.setdefault(schema, set()).add(table)
    return out


def main(crates):
    made, bad = schemas(), 0
    for crate in crates:
        found, missing, earlier = statements(crate)
        if not missing:
            continue  # (It keeps nothing of its own.)
        every = frozenset(missing)
        stores = sum(1 for tables in made.values() if tables & missing)
        path = []
        while missing and made and len(path) < 4:
            best = max(sorted(made), key=lambda s: len(made[s] & missing))
            if not made[best] & missing:
                break
            path.append(best)
            missing = missing - made[best]
        if not path:
            print(f"{crate}: no test made its tables on Postgres")
            bad += 1
            continue
        fixed = [(at, q) for at, q in found if q]
        script = f"SET search_path = {', '.join(path)};\n" + "".join(f"\\warn @@ {at}\nPREPARE one AS {q}\n;\nDEALLOCATE ALL;\n" for at, q in fixed)
        err = subprocess.run(PSQL, input=script, capture_output=True, text=True).stderr
        at, refused, old = "", [], 0
        for line in err.splitlines():
            if line.startswith("@@ "):
                at = line[3:]
            elif (gone := re.search(r'ERROR:  relation "([\w.]+)" does not exist', line)) and gone.group(1) not in every:
                old += 1  # A table of an earlier release, moved once, or another server's.
            elif (gone := re.search(r'ERROR:  column "(\w+)" does not exist', line)) and gone.group(1) in earlier:
                old += 1
            elif "ERROR:" in line:
                refused.append(f"  {at}: {line.split('ERROR:', 1)[1].strip()}")
        asked = err.count("@@ ")
        print(f"{crate}: {stores} stores of its tests were on Postgres; {asked} statements prepared, {len(refused)} refused; {len(found) - len(fixed)} are put together at run time" + (f"; {old} are about what it doesn't make (an earlier release's, another server's)" if old else "") + (f"; no schema has {', '.join(sorted(missing))}" if missing else ""))
        if asked != len(fixed):
            print(f"  only {asked} of {len(fixed)} were read: {err.splitlines()[-1:]}")
            bad += 1
        for r in refused:
            print(r)
        bad += len(refused)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
