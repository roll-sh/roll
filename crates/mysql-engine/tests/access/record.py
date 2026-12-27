#!/usr/bin/env python3
"""Plays tests/access/*.txt against a real MySQL (user root, no password) and writes its answers in.

    record.py HOST PORT FILE…

A line `who: statement` runs as that user, each on a connection of its own that is opened when the
name is first met (`who+: …` opens a new one, `who/db: …` is on that database). What follows is the
answer: `  | a | b` a row, `  ! code state message`, `  ? level code message` a warning, nothing for
an OK. Before each file the server has no users but its own, and only its own databases.
"""
import re, socket, struct, sys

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

class Failed(Exception):
    pass

class Client:
    def __init__(self, host, port, user, db=None):
        self.s = socket.create_connection((host, port))
        self.f = self.s.makefile("rb")
        self.packet()
        caps = 0x1 | 0x200 | 0x8000 | 0x80000 | 0x1000000 | 0x20000 | (8 if db else 0)
        self.seq = 1
        self.send(struct.pack("<IIB23x", caps, 1 << 24, 255) + user.encode() + b"\0" + b"\0" + (db.encode() + b"\0" if db else b"") + b"caching_sha2_password\0")
        p = self.packet()
        while p[0] not in (0, 0xFF):
            p = self.packet()
        if p[0] == 0xFF:
            raise Failed(self.error(p))

    def send(self, b):
        self.s.sendall(struct.pack("<I", len(b))[:3] + bytes([self.seq]) + b)

    def packet(self):
        h = self.f.read(4)
        self.seq = h[3] + 1
        return self.f.read(int.from_bytes(h[:3], "little"))

    def error(self, p):
        return f"! {struct.unpack_from('<H', p, 1)[0]} {p[4:9].decode()} {p[9:].decode()}"

    def more(self, ok):
        at = 1
        for _ in range(2):
            at += {0xFC: 3, 0xFD: 4, 0xFE: 9}.get(ok[at], 1)
        return bool(ok[at] & 8)

    def query(self, sql):
        self.seq = 0
        self.send(b"\3" + sql.encode())
        out, more = [], True
        while more:
            answer, more = self.result()
            out += answer
        return out

    def result(self):
        p = self.packet()
        if p[0] == 0xFF:
            return [self.error(p)], False
        if p[0] == 0:
            return [], self.more(p)
        columns = [self.packet() for _ in range(p[0])]
        out = []
        while True:
            p = self.packet()
            if p[0] == 0xFF:
                return out + [self.error(p)], False
            if p[0] == 0xFE and len(p) < 0xFFFFFF:
                return out, self.more(p)
            row, at = [], 0
            for _ in columns:
                v, at = lenenc(p, at)
                row.append("NULL" if v is None else v.decode("utf8", "replace").replace("\n", "\\n"))
            out.append("| " + " | ".join(row))

def fresh(root):
    for u in root.query("select concat(quote(user),'@',quote(host)) from mysql.user where user not like 'mysql.%' and user<>'root'"):
        assert not root.query("drop user " + u[2:])
    for d in root.query("select schema_name from information_schema.schemata where schema_name not in ('mysql','sys','information_schema','performance_schema','t')"):
        root.query(f"alter database `{d[2:]}` read only = 0")
        assert not root.query(f"drop database `{d[2:]}`")
    for v in ("partial_revokes=default", "mandatory_roles=default", "activate_all_roles_on_login=default"):
        root.query("set global " + v)

def main():
    host, port, *files = sys.argv[1:]
    for name in files:
        root = Client(host, int(port), "root")
        fresh(root)
        sessions, out = {"root": root}, []
        for line in open(name, encoding="utf-8").read().split("\n"):
            if line.startswith("  "):
                continue
            out.append(line)
            m = re.match(r"([a-z_0-9]+)(\+?)(?:/([a-z_0-9]+))?: (.*)$", line)
            if not m:
                continue
            who, again, db, sql = m.groups()
            key = who + "/" + db if db else who
            if again or key not in sessions:
                try:
                    sessions[key] = Client(host, int(port), who, db)
                except Failed as e:
                    out.append(f"  {e}")
                    continue
            s = sessions[key]
            answer = s.query(sql)
            out += ["  " + a for a in answer]
            if not re.match(r"(?i)show (warnings|errors)", sql) and not any(a.startswith("!") for a in answer):
                out += ["  ? " + w[2:].replace(" | ", " ", 2) for w in s.query("show warnings")]
        open(name, "w", encoding="utf-8").write("\n".join(out))
        print(name, len(out))

main()
