"""Asks a real MySQL 8.4.13 what it makes of statements, over its own protocol (nothing to install),
and writes the answers the tests hold the parser against.

    python3 -I ask.py corpus/*.sql views.sql keywords.txt      127.0.0.1:3307, root without a password

`x.sql` gives `x.out`; keywords.txt is written again from its `form` lines. Statements are separated by
lines that hold only `--;`; a first line `--mode ANSI_QUOTES,…` sets sql_mode for it and those after.

corpus: each statement is prepared, not run: `ok <number of ?>`, or `<code> <sqlstate> <message, as
JSON>`. Preparing also looks names up, so a statement with 1146 or 1054 has parsed.
views.sql: queries over the tables of SETUP: `[column names, what SHOW CREATE VIEW has after AS]`, as
JSON, null where the server has none.
"""
import json, os, socket, struct, sys
from concurrent.futures import ProcessPoolExecutor


class Refused(Exception):
    pass


class Mysql:
    def __init__(self, host="127.0.0.1", port=3307):
        self.s = socket.create_connection((host, port))
        self.f = self.s.makefile("rb")
        self.read()
        # LONG_PASSWORD LONG_FLAG PROTOCOL_41 TRANSACTIONS SECURE_CONNECTION MULTI_STATEMENTS MULTI_RESULTS
        # PLUGIN_AUTH; utf8mb4_general_ci; an empty answer is an empty password.
        flags = 0x1 | 0x4 | 0x200 | 0x2000 | 0x8000 | 0x10000 | 0x20000 | 0x80000
        self.send(struct.pack("<IIB23x", flags, 1 << 24, 45) + b"root\0\0" + b"mysql_native_password\0", 1)
        p = self.read()
        if p[0] == 0xFE:
            self.send(b"", 3)
            p = self.read()
        while p[0] == 1:
            p = self.read()
        if p[0] == 0xFF:
            raise Exception(p)

    def send(self, body, seq=0):
        self.s.sendall(struct.pack("<I", len(body))[:3] + bytes([seq]) + body)

    def read(self):
        h = self.f.read(4)
        p = self.f.read(h[0] | h[1] << 8 | h[2] << 16)
        return p

    @staticmethod
    def check(p):
        if p[0] == 0xFF:
            code = struct.unpack("<H", p[1:3])[0]
            raise Refused(code, p[4:9].decode(), p[9:].decode("utf8", "surrogateescape"))
        return p

    @staticmethod
    def lenenc(p, i):
        n = p[i]
        if n < 0xFB:
            return n, i + 1
        if n == 0xFB:
            return None, i + 1
        w = {0xFC: 2, 0xFD: 3, 0xFE: 8}[n]
        return int.from_bytes(p[i + 1:i + 1 + w], "little"), i + 1 + w

    def strings(self, p, count):
        out, i = [], 0
        for _ in range(count):
            n, i = self.lenenc(p, i)
            out.append(None if n is None else p[i:i + n].decode("utf8", "replace"))
            i += n or 0
        return out

    def columns(self, n):
        names = [self.strings(self.read(), 5)[4] for _ in range(n)]
        if n:
            self.read()
        return names

    def prepare(self, sql):
        """(parameters, column names); raises Refused."""
        self.send(b"\x16" + sql)
        p = self.check(self.read())
        stmt, cols, params = struct.unpack("<IHH", p[1:9])
        self.columns(params)
        names = self.columns(cols)
        self.send(b"\x19" + struct.pack("<I", stmt))
        return params, names

    def query(self, sql):
        """Rows of the first result, its names first; raises Refused."""
        self.send(b"\x03" + sql)
        first, more = None, True
        while more:
            p = self.check(self.read())
            if p[0] == 0:
                _, i = self.lenenc(p, 1)
                _, i = self.lenenc(p, i)
                status, rows = struct.unpack("<H", p[i:i + 2])[0], []
            else:
                n, _ = self.lenenc(p, 0)
                rows = [self.columns(n)]
                while True:
                    p = self.check(self.read())
                    if p[0] == 0xFE and len(p) < 9:
                        break
                    rows.append(self.strings(p, n))
                status = struct.unpack("<H", p[3:5])[0]
            first = rows if first is None else first
            more = status & 8
        return first


SETUP = """CREATE TABLE t (a INT, b INT, c VARCHAR(20), d DATETIME, j JSON, id INT PRIMARY KEY, KEY ib (b),
FULLTEXT KEY fc (c))"""


def connect(name):
    """A connection to a new database of its own."""
    db = Mysql()
    for sql in ("DROP DATABASE IF EXISTS " + name, "CREATE DATABASE " + name, "USE " + name):
        db.query(sql.encode())
    return db


def statements(path):
    """(sql_mode, statement) for each of a file."""
    mode = b""
    for block in open(path, "rb").read().removesuffix(b"\n").split(b"\n--;\n"):
        if block.startswith(b"--mode"):
            line, _, block = block.partition(b"\n")
            mode = line[7:]
        yield mode, block


def corpus(path):
    db, out = connect("ask_" + os.path.basename(path).split(".")[0]), []
    for mode, sql in statements(path):
        db.query(b"SET sql_mode = '%s'" % mode)
        try:
            out.append("ok %d" % db.prepare(sql)[0])
        except Refused as e:
            code, state, message = e.args
            out.append("%d %s %s" % (code, state, json.dumps(message, ensure_ascii=False)))
    return out


def views(part):
    index, items = part
    db, out = connect("ask_views%d" % index), []
    db.query(SETUP.encode())
    for mode, sql in items:
        db.query(b"SET sql_mode = '%s'" % mode)
        names = view = None
        try:
            names = db.prepare(sql)[1]
            db.query(b"CREATE OR REPLACE VIEW v AS " + sql)
            db.query(b"SET sql_mode = ''")  # ANSI_QUOTES would quote its names otherwise
            view = db.query(b"SHOW CREATE VIEW v")[1][1].split(" VIEW `v` AS ", 1)[1]
            view = view.replace("ask_views%d" % index, "ask")
        except Refused:
            pass
        out.append(json.dumps([names, view], ensure_ascii=False))
    return out


def keywords(part):
    index, forms, words = part
    db, out = connect("ask_words%d" % index), []
    db.query(SETUP.encode())
    db.query(b"SET sql_mode = ''")
    for word in words:
        said = ""
        for form in forms:
            try:
                db.prepare(form.replace("%s", word).encode())
                said += "."
            except Refused as e:
                said += "x" if e.args[0] == 1064 else "."
        out.append(word + " " + said)
    return out


def parts(items, n=8):
    size = -(-len(items) // n)
    return [items[i:i + size] for i in range(0, len(items), size)]


def main():
    def write(path, lines):
        with open(path, "w", errors="surrogateescape") as f:
            f.write("\n".join(lines) + "\n")

    with ProcessPoolExecutor(8) as pool:
        waiting = []
        for path in sys.argv[1:]:
            name = os.path.basename(path)
            if name == "keywords.txt":
                head = [line for line in open(path).read().splitlines() if line.startswith(("#", "form "))]
                forms = [line[5:] for line in head if line.startswith("form ")]
                rows = Mysql().query(b"SELECT word FROM information_schema.keywords ORDER BY word")[1:]
                jobs = [(i, forms, words) for i, words in enumerate(parts([r[0] for r in rows]))]
                waiting.append((path, head, [pool.submit(keywords, job) for job in jobs]))
            elif name == "views.sql":
                jobs = list(enumerate(parts(list(statements(path)))))
                waiting.append((path[:-4] + ".out", [], [pool.submit(views, job) for job in jobs]))
            else:
                waiting.append((path[:-4] + ".out", [], [pool.submit(corpus, path)]))
        for path, head, jobs in waiting:
            write(path, head + [line for job in jobs for line in job.result()])


if __name__ == "__main__":
    main()
