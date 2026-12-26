#!/usr/bin/env python3
"""Asks a MySQL server for expressions' values: tests/cases/*.txt, which tests/server.rs replays.

    record.py HOST PORT FILE…      (user root, no password; the files are rewritten in place)

A case may also be `[loose] <column type> <- <expression>`: what a column of that type keeps of it, in
strict mode or without one; or `<aggregate of c> <type> <- <a> | <b> | …`: over those values cast to
the type; or `<expression> @ <column type> <- <value>`: over a column `c` that holds the value.

`in <time zone>: ` before a case makes that the session's time zone; its names must be loaded
(mysql_tzinfo_to_sql /usr/share/zoneinfo | mysql mysql).

A file has a case a line: the expression, then (after the first tab) the server's answer, which this
replaces. An answer is `= type flags collation length decimals <tab> value <tab> warnings`, or
`! code sqlstate message`. Values and messages are escaped as Python's unicode_escape does bytes.
"""
import os, re, socket, struct, sys

class Client:
    def __init__(self, host, port):
        self.s = socket.create_connection((host, port))
        self.f = self.s.makefile("rb")
        self.packet()
        caps = 0x1 | 0x200 | 0x8000 | 0x80000 | 0x1000000  # long password, 4.1, secure, plugins, no EOF
        self.seq = 1
        self.send(struct.pack("<IIB23x", caps, 1 << 24, 255) + b"root\0" + b"\0" + b"caching_sha2_password\0")
        p = self.packet()
        while p[0] not in (0, 0xFF):
            p = self.packet()
        assert p[0] == 0, p

    def send(self, b):
        self.s.sendall(struct.pack("<I", len(b))[:3] + bytes([self.seq]) + b)

    def packet(self):
        h = self.f.read(4)
        self.seq = h[3] + 1
        return self.f.read(int.from_bytes(h[:3], "little"))

    def query(self, sql):
        """(columns, rows), or an error's (code, state, message)."""
        self.seq = 0
        self.send(b"\3" + sql)
        p = self.packet()
        if p[0] == 0xFF:
            return error(p)
        if p[0] == 0:
            return [], []
        cols = [column(self.packet()) for _ in range(p[0])]
        rows = []
        while True:
            p = self.packet()
            if p[0] == 0xFF:
                return error(p)
            if p[0] == 0xFE and len(p) < 0xFFFFFF and len(p) > 5:
                return cols, rows
            row, at = [], 0
            for _ in cols:
                v, at = lenenc(p, at)
                row.append(v)
            rows.append(row)

def error(p):
    return struct.unpack_from("<H", p, 1)[0], p[4:9].decode(), p[9:]

def lenenc(p, at):
    n = p[at]
    at += 1
    if n == 0xFB:
        return None, at
    size = {0xFC: 2, 0xFD: 3, 0xFE: 8}.get(n)
    if size:
        n = int.from_bytes(p[at:at + size], "little")
        at += size
    return p[at:at + n], at + n

def column(p):
    at = 0
    for _ in range(6):
        _, at = lenenc(p, at)
    charset, length, kind, flags, decimals = struct.unpack_from("<HIBHB", p, at + 1)
    return kind, flags, charset, length, decimals

def esc(b):
    return "".join(chr(c) if 32 <= c < 127 and c != 92 else {9: "\\t", 10: "\\n", 92: "\\\\"}.get(c, "\\x%02x" % c) for c in b)

SETUP = [b"create database if not exists t", b"set names utf8mb4", b"set character_set_results=NULL", b"set time_zone='+02:00'", b"set timestamp=1709210096.123456"]

tables = {}

def stored(c, expr, read="c"):
    """Puts the value in a table of one column and reads it (or an expression over it) back."""
    column, value = expr.split(" <- ")
    loose = column.startswith("loose ")
    column = column.removeprefix("loose ")
    if column not in tables:
        tables[column] = f"s{len(tables)}_{os.getpid()}"
        assert len(c.query(f"create table t.{tables[column]}(c {column})".encode())) == 2, column
    t = tables[column]
    c.query(f"delete from t.{t}".encode())
    c.query(b"set sql_mode=" + (b"''" if loose else b"default"))
    r = c.query(f"insert into t.{t} values({value})".encode())
    warnings = c.query(b"show warnings")[1]
    c.query(b"set sql_mode=default")
    if len(r) == 3:
        return (r[0], r[1], r[2].replace(t.encode(), b"t")), warnings
    r = c.query(f"select {read} from t.{t}".encode())
    if read != "c":
        warnings = [[a, b, m.replace(t.encode(), b"t")] for a, b, m in c.query(b"show warnings")[1]]
        r = (r[0], r[1], r[2].replace(t.encode(), b"t")) if len(r) == 3 else r
    return r, warnings

AGGREGATE = re.compile(r"^([a-z_]+\(c(?:,c)?\)) (.*) <- (.*)$")

def answer(c, expr):
    if m := re.match(r"in ([^ ]+): (.*)$", expr):
        assert len(c.query(f"set time_zone='{m[1]}'".encode())) == 2, m[1]
        a = answer(c, m[2])
        c.query(SETUP[2])
        return a
    warnings = None
    if " @ " in expr:
        read, column = expr.split(" @ ")
        r, warnings = stored(c, column, read)
    elif m := AGGREGATE.match(expr):
        rows = " union all ".join(f"select cast({v} as {m[2]}) c" for v in m[3].split(" | "))
        r = c.query(f"select {m[1]} from ({rows}) t".encode())
    elif " <- " in expr:
        r, warnings = stored(c, expr)
    else:
        r = c.query(b"select " + expr.encode())
    if len(r) == 3:
        return f"! {r[0]} {r[1]} {esc(r[2])}"
    cols, rows = r
    v = rows[0][0]
    if warnings is None:
        warnings = c.query(b"show warnings")[1]
    w = "; ".join(f"{a.decode()} {b.decode()} {esc(m)}" for a, b, m in warnings)
    return "= %d %d %d %d %d\t%s\t%s" % (*cols[0], "NULL" if v is None else "'" + esc(v) + "'", w)

def main():
    host, port, *files = sys.argv[1:]
    c = Client(host, int(port))
    for q in SETUP:
        assert len(c.query(q)) == 2
    for name in files:
        lines = [l.rstrip("\n").split("\t")[0] for l in open(name, encoding="utf-8")]
        out = [l if not l or l.startswith("#") else f"{l}\t{answer(c, l)}" for l in lines]
        open(name, "w", encoding="utf-8").write("\n".join(out) + "\n")
        print(name, len(out))

main()
