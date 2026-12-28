#!/usr/bin/env python3
"""How long an owner's queries take on roll sqlite while another owner's long ones run (docs/databases/sqlite-on.md, step 4).

    sqlite-fair.py A B

A and B are files (0600) with a database a line: its http_url and a token of it. A's, up to eight, get 32 long statements at a time for
some 20 seconds; B's first is asked for one row and for a few tens of milliseconds of counting, alone and beside those. Nothing is
written. It's load on real nodes: ctrl-c ends it, and with it whatever it had asked for. Standard library only.
"""
import http.client, json, sys, threading, time
from urllib.parse import urlsplit

COUNT = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {}) SELECT count(*) FROM s"
SMALL, MEDIUM, LONG = "SELECT 1", COUNT.format(300_000), COUNT.format(3_000_000)


class Database:
    def __init__(self, line):
        self.url, self.token = line.split()

    def client(self):
        u = urlsplit(self.url)
        kind = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
        c = kind(u.netloc, timeout=60)

        def ask(sql):
            c.request("POST", "/query", json.dumps({"sql": sql}), {"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"})
            r = c.getresponse()
            return r.status, r.read()[:300]
        return ask


def measure(what, db, sql, secs):
    ask, took, refused, until = db.client(), [], {}, time.monotonic() + secs
    ask(SMALL)  # (It's awake, and connected.)
    while time.monotonic() < until:
        began = time.monotonic()
        status, said = ask(sql)
        if status == 200:
            took.append((time.monotonic() - began) * 1e3)
        else:
            refused[status] = said
        time.sleep(0.02)
    took.sort()
    at = lambda p: took[int((len(took) - 1) * p)] if took else float("nan")
    print(f"{what:44} p50 {at(.5):7.1f} ms   p99 {at(.99):7.1f} ms   longest {at(1):7.1f} ms   of {len(took)}", f"refused: {refused}" if refused else "", flush=True)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    a, b = ([Database(l) for l in open(f) if l.strip()] for f in sys.argv[1:])
    go, done = threading.Event(), []
    for what, sql in ("B, one row, alone", SMALL), ("B, counting, alone", MEDIUM):
        measure(what, b[0], sql, 4)

    def long(db):
        ask = db.client()
        while not go.is_set():
            try:
                done.append(ask(LONG)[0])
            except OSError:
                ask = db.client()
    # (Daemons: the process doesn't wait for them when it's stopped.)
    all_ = [threading.Thread(target=long, args=(a[n % len(a)],), daemon=True) for n in range(32)]
    for t in all_:
        t.start()
    time.sleep(2)
    for what, db, sql in ("B, one row, beside 32 long ones of A", b[0], SMALL), ("B, counting, beside 32 long ones of A", b[0], MEDIUM), ("A, one row, beside its own long ones", a[0], SMALL):
        measure(what, db, sql, 6)
    go.set()
    for t in all_:
        t.join(60)
    print(f"A's long ones: {done.count(200)} done, {len(done) - done.count(200)} refused")


main()
