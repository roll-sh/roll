"""What applications do with Python's clients: client.py <libsql | turso_serverless> <url> <token>"""

import importlib
import socket
import subprocess
import sys
import threading
import time
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from multiprocessing import get_context

NAME, URL, TOKEN = sys.argv[1:4]


def proxy(to):
    """Hands on what it gets, but a request that says "break me" runs, and its client hears nothing."""
    listener = socket.create_server(("127.0.0.1", 0))
    print(listener.getsockname()[1], flush=True)

    def serve(client):
        server = socket.create_connection(to)
        breaks = threading.Event()

        def answers():
            while (data := server.recv(65536)) and not breaks.is_set():
                client.sendall(data)
            client.shutdown(socket.SHUT_RDWR)

        threading.Thread(target=answers, daemon=True).start()
        seen = b""
        while data := client.recv(65536):
            seen = seen[-20:] + data
            if b"break me" in seen:
                breaks.set()
            server.sendall(data)

    while True:
        threading.Thread(target=serve, args=(listener.accept()[0],), daemon=True).start()


def connect(url=URL, **how):
    return importlib.import_module(NAME).connect(url, auth_token=TOKEN, **how)


def all_of(c, sql, args=()):
    return c.execute(sql, args).fetchall()


def fails(says, what, *args):
    try:
        what(*args)
    except Exception as e:
        assert says in str(e), f"{e!r} doesn't say {says!r}"
        return e
    raise AssertionError(f"it worked, and should have said {says!r}")


def add(i):
    c = connect(isolation_level=None)
    c.execute("INSERT INTO log VALUES (?)", (i,))
    # One that reads what it then changes begins as a writer, so that they take turns.
    c.execute("BEGIN IMMEDIATE")
    [(score,)] = all_of(c, "SELECT score FROM users WHERE id = 1")
    c.execute("UPDATE users SET score = ? WHERE id = 1", (score + 1,))
    c.commit()
    c.close()


def main():
    libsql = NAME == "libsql"
    c, other = connect(), connect()

    # A migration: several statements at once. (On the cursor: libsql's `Connection.executescript` keeps its errors to itself.)
    c.cursor().executescript("""
        CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT UNIQUE NOT NULL, n INTEGER, score REAL, photo BLOB); -- and
        CREATE TABLE log (n);
        CREATE TABLE posts (author INTEGER NOT NULL REFERENCES users (id), title TEXT);""")
    fails("already exists", c.cursor().executescript, "CREATE TABLE log (n); CREATE TABLE later (n)")
    # (One that fails: turso_serverless stops there, libsql goes on with what's after it.)
    assert all_of(c, "SELECT count(*) FROM sqlite_schema WHERE name = 'later'") == [(1 if libsql else 0,)]

    # Every kind of value, there and back.
    for n in [0, -1, 2**31, 2**53 + 1, 2**63 - 1, -(2**63)]:
        for score in [0.0, 0.1, -1e300]:
            # (libsql sends what is over 32 bits as a float, which rounds it from 2^53 on: as text it's exact in an INTEGER column.)
            row = (1, "é'\n\"\0", str(n) if libsql else n, score, bytes([0, 1, 254, 255]))
            assert c.execute("INSERT INTO users VALUES (?, ?, ?, ?, ?)", row).lastrowid == 1
            [got] = all_of(c, "SELECT * FROM users WHERE n = ?", row[2:3])
            assert got == (*row[:2], n, *row[3:]) and [type(v) for v in got] == [int, str, int, float, bytes], got
            c.rollback()
    if libsql:
        assert all_of(c, "SELECT ?", (2**53 + 1,)) == [(2.0**53,)]
    assert all_of(c, "SELECT ?, ?", (None, b"")) == [(None, b"")]

    # An INSERT begins a transaction, which others see once it's committed.
    c.executemany("INSERT INTO users (email, score) VALUES (?, ?)", [("a@example.com", 0), ("b@example.com", None)])
    assert c.in_transaction and all_of(other, "SELECT count(*) FROM users") == [(0,)]
    # It goes on after a statement that failed.
    e = fails("UNIQUE constraint failed: users.email", c.execute, "INSERT INTO users (email) VALUES ('a@example.com')")
    assert isinstance(e, ValueError if libsql else c.IntegrityError), repr(e)
    c.commit()
    assert not c.in_transaction and all_of(other, "SELECT count(*) FROM users") == [(2,)]
    fails("FOREIGN KEY constraint failed", c.execute, "INSERT INTO posts VALUES (99, 'x')")
    c.rollback()
    fails("no such table: nowhere", c.execute, "SELECT * FROM nowhere")
    with c:
        c.execute("DELETE FROM users WHERE id = 2")
    try:
        with c:
            c.execute("DELETE FROM users")
            raise KeyError
    except KeyError:
        pass
    assert all_of(other, "SELECT id FROM users") == [(1,)]

    # Rows one by one, and something else asked before the last.
    many = c.execute("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 20000) SELECT i, 'a longer row' FROM s")
    assert many.fetchone() == (1, "a longer row") and all_of(c, "SELECT 1") == [(1,)]
    assert len(many.fetchall()) == 19999

    # Many at once. (Threads of one process don't help libsql: it keeps Python's lock while it waits for an answer.)
    with ProcessPoolExecutor(4, get_context("spawn")) if libsql else ThreadPoolExecutor(16) as pool:
        list(pool.map(add, range(40)))
    assert all_of(c, "SELECT count(*), count(DISTINCT n), (SELECT score FROM users) FROM log") == [(40, 40, 40.0)]

    # An answer that is lost: the client says so, doesn't do it again by itself, and goes on.
    at = URL.split("//")[1].split(":")
    with subprocess.Popen([sys.executable, __file__, "proxy", *at], stdout=subprocess.PIPE, text=True) as broken:
        lossy = connect(f"http://127.0.0.1:{int(broken.stdout.readline())}", isolation_level=None)
        assert all_of(lossy, "SELECT count(*) FROM log") == [(40,)]
        print("lost:", repr(fails("", lossy.execute, "INSERT INTO log VALUES (?)", ("break me",))))
        time.sleep(1)
        assert all_of(other, "SELECT count(*) FROM log WHERE n = 'break me'") == [(1,)]
        assert all_of(lossy, "SELECT count(*) FROM log") == [(41,)]
        broken.kill()

    # A pause longer than a stream lives, after a read and after a commit. And one within a transaction, which is over then.
    left = connect()
    left.execute("DELETE FROM log")
    time.sleep(11)
    c.execute("INSERT INTO log VALUES (41)")
    c.commit()
    print("left:", repr(fails("stream isn't there any more", left.commit)))
    time.sleep(11)
    assert all_of(c, "SELECT count(*) FROM log") == [(42,)]
    c.close()
    print("ok")


if __name__ == "__main__":
    proxy((URL, int(TOKEN))) if NAME == "proxy" else main()
