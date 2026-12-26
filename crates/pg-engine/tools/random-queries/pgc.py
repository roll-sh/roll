"""A small PostgreSQL wire client (trust or cleartext auth), enough for a fuzzer.

Conn.simple(sql) -> list of (tag, rows, sqlstate, message); rows are tuples of str/None.
Conn.ext(sql, params, name) -> the same, one entry, by Parse/Bind/Execute.
Conn.send_simple / Conn.read allow asking two servers at once.
"""
import socket, struct


class Gone(Exception):
    pass


class Conn:
    def __init__(self, port, db="postgres", user="postgres", password="pw", timeout=30):
        self.port, self.db, self.password = port, db, password
        self.s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
        self.s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = b""
        body = struct.pack("!i", 196608)
        for k, v in (("user", user), ("database", db), ("client_encoding", "UTF8")):
            body += k.encode() + b"\0" + v.encode() + b"\0"
        body += b"\0"
        self.s.sendall(struct.pack("!i", len(body) + 4) + body)
        self.named = set()
        while True:
            t, b = self.msg()
            if t == b"R":
                kind = struct.unpack("!i", b[:4])[0]
                if kind == 3:
                    p = password.encode() + b"\0"
                    self.s.sendall(b"p" + struct.pack("!i", len(p) + 4) + p)
                elif kind != 0:
                    raise Gone(f"auth method {kind}")
            elif t == b"E":
                raise Gone(str(self.err(b)))
            elif t == b"Z":
                return

    def more(self):
        try:
            d = self.s.recv(1 << 16)
        except (OSError, socket.timeout) as e:
            raise Gone(repr(e))
        if not d:
            raise Gone("closed")
        self.buf += d

    def msg(self):
        while len(self.buf) < 5:
            self.more()
        n = struct.unpack("!i", self.buf[1:5])[0] + 1
        while len(self.buf) < n:
            self.more()
        t, b = self.buf[:1], self.buf[5:n]
        self.buf = self.buf[n:]
        return t, b

    @staticmethod
    def err(b):
        f = {}
        for x in b.split(b"\0"):
            if x:
                f[chr(x[0])] = x[1:].decode("utf8", "replace")
        return f.get("C", "?????"), f.get("M", "")

    def put(self, data):
        try:
            self.s.sendall(data)
        except OSError as e:
            raise Gone(repr(e))

    def send_simple(self, sql):
        q = sql.encode() + b"\0"
        self.put(b"Q" + struct.pack("!i", len(q) + 4) + q)

    def send_ext(self, sql, params, name=""):
        m, nm = b"", name.encode() + b"\0"

        def add(t, body):
            nonlocal m
            m += t + struct.pack("!i", len(body) + 4) + body

        if not name or name not in self.named:
            add(b"P", nm + sql.encode() + b"\0" + struct.pack("!h", 0))
            if name:
                self.named.add(name)
        body = b"\0" + nm + struct.pack("!h", 0) + struct.pack("!h", len(params))
        for p in params:
            if p is None:
                body += struct.pack("!i", -1)
            else:
                e = p.encode()
                body += struct.pack("!i", len(e)) + e
        add(b"B", body + struct.pack("!h", 0))
        add(b"E", b"\0" + struct.pack("!i", 0))
        add(b"S", b"")
        self.put(m)

    def read(self):
        out, rows = [], []
        while True:
            t, b = self.msg()
            if t == b"D":
                n = struct.unpack("!h", b[:2])[0]
                at, r = 2, []
                for _ in range(n):
                    ln = struct.unpack("!i", b[at:at + 4])[0]
                    at += 4
                    if ln < 0:
                        r.append(None)
                    else:
                        r.append(b[at:at + ln].decode("utf8", "replace"))
                        at += ln
                rows.append(tuple(r))
            elif t == b"C":
                out.append((b[:-1].decode(), rows, None, ""))
                rows = []
            elif t == b"E":
                c, m = self.err(b)
                out.append(("ERROR", [], c, m))
                rows = []
            elif t == b"Z":
                return out

    def simple(self, sql):
        self.send_simple(sql)
        return self.read()

    def ext(self, sql, params, name=""):
        self.send_ext(sql, params, name)
        return self.read()

    def close(self):
        try:
            self.s.close()
        except OSError:
            pass
