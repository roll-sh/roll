#!/usr/bin/env python3
"""Whether SERIALIZABLE transactions of real, concurrent sessions are serializable.

    tools/serializable-stress.py <port> [--seconds 60] [--seed 1] [--sessions 8] [--shape mixed]
                                 [--host 127.0.0.1] [--user postgres] [--db postgres] [--password pw]

Exit status 0: every result has a serial order; 1: an anomaly, printed with the transactions of the
cycle; 2: the run itself went wrong. Works on PostgreSQL as on roll-engine (compare the refusals).

How it knows. Rows sit in groups. A transaction reads whole groups, by one of several access paths,
adds rows to groups, and moves or deletes rows that were there from the start (each once at most).
So each read says whose changes it saw and whose it didn't, for every change ever committed to that
group. "Saw" puts the writer before the reader, "didn't see" the reader before the writer; a cycle
among committed transactions means no serial order gives these results. No timing enters into it: a
slow machine finds less, never something false. Every shape comes up by itself (write skew, the
batch report, the receipt report, cycles of three and more); --shape narrows the choice to make one
frequent.

--farm <file>: a turn of the test farm (tools/farm/node.py): the shape comes from the seed, an anomaly is a JSON line in the
file, and the last line of the output is the turn's counts.

Shapes: mixed; skew (two groups, read one and write the other); batch (writers that read a group and
add to another, closers, reports, many READ ONLY); ring (three groups in a ring); prepared (every
writer by PREPARE TRANSACTION; needs max_prepared_transactions); index (reads by index alone, more
moves); orders (no threads: three transactions of a few small statements on eight rows, interleaved at random one statement
at a time, and every serial order of the committed ones tried on a model of the statements: one must give each what it read,
and the table as it is; by rv-a374-2).
"""
import argparse, collections, itertools, json, os, random, socket, struct, sys, threading, time


class Failed(Exception):
    """An ERROR: its SQLSTATE."""


class Conn:
    """The simple query protocol, trust or password authentication."""

    def __init__(self, a):
        self.s = socket.create_connection((a.host, a.port), timeout=60)
        self.s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = b""
        body = struct.pack("!i", 196608) + b"".join(x.encode() + b"\0" for x in ("user", a.user, "database", a.db)) + b"\0"
        self.s.sendall(struct.pack("!i", len(body) + 4) + body)
        while True:
            t, b = self.message()
            if t == b"R" and struct.unpack("!i", b[:4])[0] == 3:
                p = a.password.encode() + b"\0"
                self.s.sendall(b"p" + struct.pack("!i", len(p) + 4) + p)
            elif t == b"R" and struct.unpack("!i", b[:4])[0] != 0:
                raise OSError("this authentication method isn't supported: use trust or password")
            elif t == b"E":
                raise OSError(b.decode("utf8", "replace"))
            elif t == b"Z":
                return

    def take(self, n):
        while len(self.buf) < n:
            d = self.s.recv(1 << 16)
            if not d:
                raise OSError("the server closed the connection")
            self.buf += d
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def message(self):
        h = self.take(5)
        return h[:1], self.take(struct.unpack("!i", h[1:])[0] - 4)

    def q(self, sql):
        """The last statement's rows; Failed at an ERROR."""
        b = sql.encode() + b"\0"
        self.s.sendall(b"Q" + struct.pack("!i", len(b) + 4) + b)
        rows, last, code, tag = [], [], None, ""
        while True:
            t, b = self.message()
            if t == b"D":
                at, row = 2, []
                for _ in range(struct.unpack("!h", b[:2])[0]):
                    n = struct.unpack("!i", b[at : at + 4])[0]
                    at += 4
                    row.append(None if n < 0 else b[at : at + n].decode())
                    at += max(n, 0)
                rows.append(row)
            elif t == b"C":
                last, rows, tag = rows, [], b[:-1].decode()
            elif t == b"E":
                code = next(f[1:].decode() for f in b.split(b"\0") if f[:1] == b"C")
            elif t == b"Z":
                if code:
                    raise Failed(code)
                self.tag = tag
                return last


SEEDED = 6  # rows a group has from the start
SHAPES = ("mixed", "skew", "batch", "ring", "prepared", "index", "orders")

# How a group is read: the settings, and the condition on group {g}.
SEQ = "SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off"
IDX = "SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = on; SET LOCAL enable_indexonlyscan = on; SET LOCAL enable_bitmapscan = off"
BMP = "SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = on"
PATHS = {
    "seq": (SEQ, "g = {g}"),
    "btree": (IDX, "g = {g}"),
    "btree range": (IDX, "g > {g} - 1 AND g < {g} + 1"),
    "bitmap": (BMP, "g = {g}"),
    "hash": (IDX, "h = {g}"),
    "gist": (IDX, "r && int4range({g}, {g} + 1)"),
    "gin": (BMP, "a @> ARRAY[{g}]"),
    "brin": (BMP, "b BETWEEN {g} AND {g}"),
    "spgist": (IDX, "p <@ box(point({g} - 0.4, -1), point({g} + 0.4, 1))"),
}


class Stress:
    def __init__(self, a):
        self.a, self.t = a, f"ser_{os.getpid()}_{a.seed}"
        self.lock = threading.Lock()
        self.count, self.trouble = collections.Counter(), []
        self.reads = collections.defaultdict(list)  # group -> [(transaction, versions seen)]
        self.added = collections.defaultdict(dict)  # group -> {version: transaction}
        self.left = collections.defaultdict(dict)  # group -> {seeded version: the transaction that took it out}
        self.what = {}  # transaction -> what it did, for the report
        self.ids = iter(range(1, 1 << 60))
        self.base = 0  # the first group of the present round
        self.width = {"skew": 2, "batch": 2, "ring": 3}.get(a.shape, 5)
        self.free = {}  # group -> seeded rows nobody tried to change yet
        self.stop = False
        self.running = {}  # session -> the first group of the round its transaction began in

    def setup(self, c):
        t = self.t
        c.q(f"DROP TABLE IF EXISTS {t}; CREATE TABLE {t} (id bigint, v bigint, g int, h int, r int4range, a int[], b int, p point)")
        for m, col in (("btree", "g"), ("hash", "h"), ("gist", "r"), ("gin", "a"), ("brin", "b"), ("spgist", "p")):
            c.q(f"CREATE INDEX ON {t} USING {m} ({col})")

    def row(self, ident, version, g):
        return f"({ident}, {version}, {g}, {g}, int4range({g}, {g} + 1), ARRAY[{g}], {g}, point({g}, 0))"

    def round(self, c):
        """New groups, so that reads stay small; transactions of the last round may still run."""
        first = self.base + self.width
        rows, free = [], {}
        for g in range(first, first + self.width):
            mine = [-(g * SEEDED + i) - 1 for i in range(SEEDED)]
            rows += [self.row(v, v, g) for v in mine]
            free[g] = mine
        with self.lock:
            for g, mine in free.items():
                self.free[g] = list(mine)
                self.added[g].update(dict.fromkeys(mine, 0))
        c.q(f"INSERT INTO {self.t} VALUES " + ", ".join(rows))
        with self.lock:
            self.base = first

    def plan(self, r, k):
        """A transaction: its mode, and its steps."""
        with self.lock:
            self.running[k] = self.base
            gs = list(range(self.base, self.base + self.width))
        shape = self.a.shape
        z = r.random()
        read = lambda g: ("read", g)
        if shape in ("skew", "ring"):
            i = r.randrange(len(gs))
            steps = [read(gs[i]), (r.choice(("add", "add", "move out", "delete")) if shape == "skew" else "add", gs[(i + 1) % len(gs)])]
            return ("read only" if z < 0.05 else ""), steps if z >= 0.05 else [read(g) for g in gs]
        if shape == "batch":
            if z < 0.45:
                return "", [read(gs[0]), ("add", gs[1])]
            if z < 0.6:
                return "", [("add", gs[0])]
            return r.choice(("read only", "read only", "deferrable", "")), [read(gs[0]), read(gs[1])]
        if z < 0.3:
            return r.choice(("read only", "read only", "deferrable", "")), [read(g) for g in r.sample(gs, r.randint(2, 3))]
        steps = [read(r.choice(gs)) for _ in range(r.randint(1, 2))]
        writes = ("add", "add", "move", "delete") if shape != "index" else ("add", "move", "move", "delete")
        for _ in range(r.randint(1, 2)):
            steps.append((r.choice(writes), r.choice(gs)))
        r.shuffle(steps)
        return "", steps

    def change(self, c, kind, g, gs, r, log):
        """One write; what it did goes to `log` as (dict name, group, version)."""
        if kind == "add":
            v = next(self.ids)
            c.q(f"INSERT INTO {self.t} VALUES {self.row(v, v, g)}")
            log.append(("added", g, v))
            return f"add to {g}"
        with self.lock:
            if not self.free.get(g):
                return None
            old = self.free[g].pop(r.randrange(len(self.free[g])))
        if kind == "move":
            to, v = r.choice([x for x in gs if x != g]), next(self.ids)
            c.q(
                f"UPDATE {self.t} SET v = {v}, g = {to}, h = {to}, r = int4range({to}, {to} + 1), a = ARRAY[{to}], b = {to}, p = point({to}, 0) WHERE g = {g} AND id = {old}"
            )
            if c.tag != "UPDATE 1":
                raise RuntimeError(f"{c.tag} for the row {old} of group {g}")
            log.append(("added", to, v))
        else:
            c.q(f"DELETE FROM {self.t} WHERE g = {g} AND id = {old}")
            if c.tag != "DELETE 1":
                raise RuntimeError(f"{c.tag} for the row {old} of group {g}")
        log.append(("left", g, old))
        return f"{kind} from {g}"

    def one(self, c, r, me, k):
        mode, steps = self.plan(r, k)
        gs = range(self.running[k], self.running[k] + self.width)
        begin = {"read only": " READ ONLY", "deferrable": " READ ONLY, DEFERRABLE"}.get(mode, "")
        reads, log, said = [], [], []
        kinds = [x for x in PATHS if not (self.a.shape == "index" and x == "seq")]
        writes = any(x != "read" for x, _ in steps)
        prepared = self.a.prepared and writes and (self.a.shape == "prepared" or r.random() < 0.1)
        c.q(f"BEGIN ISOLATION LEVEL SERIALIZABLE{begin}")
        if r.random() < 0.05:
            c.q("SELECT 1")  # its snapshot, a while before its first read
            time.sleep(r.random() * 0.002)
        for kind, g in steps:
            # A subtransaction that is rolled back: what it read stays read, what it wrote is gone.
            undone = r.random() < 0.08
            if undone:
                c.q("SAVEPOINT s")
            if kind == "read":
                path = r.choice(kinds)
                settings, cond = PATHS[path]
                rows = c.q(f"{settings}; SELECT v FROM {self.t} WHERE {cond.format(g=g)}")
                reads.append((g, frozenset(int(x[0]) for x in rows)))
                said.append(f"read {g} by {path}: {len(rows)} rows")
            else:
                mine = []
                did = self.change(c, kind if kind != "move out" else "move", g, gs, r, mine)
                if did and not undone:
                    log += mine
                    said.append(did)
            if undone:
                if r.random() < 0.3:
                    try:
                        c.q("SELECT 1/0")
                    except Failed as e:
                        if e.args[0] != "22012":
                            raise
                c.q("ROLLBACK TO s")
        if r.random() < 0.03:
            try:
                c.q("SELECT 1/0")
            except Failed as e:
                if e.args[0] != "22012":
                    raise
            c.q("COMMIT")
            self.count["failed blocks"] += 1
            return
        if prepared:
            c.q(f"PREPARE TRANSACTION '{self.t}_{me}'")
            time.sleep(r.random() * 0.002)
            if r.random() < 0.1:
                c.q(f"ROLLBACK PREPARED '{self.t}_{me}'")
                return
            c.q(f"COMMIT PREPARED '{self.t}_{me}'")
        else:
            c.q("COMMIT")
        with self.lock:
            self.what[me] = (mode or "read write") + (", prepared" if prepared else "") + ": " + "; ".join(said)
            for g, seen in reads:
                self.reads[g].append((me, seen))
            for d, g, v in log:
                getattr(self, d)[g][v] = me
            self.count[mode or "read write"] += 1

    def session(self, k):
        r = random.Random(f"{self.a.seed}/{k}")
        try:
            c = Conn(self.a)
            c.q("SET client_min_messages = error; SET deadlock_timeout = '50ms'")
            while not self.stop:
                with self.lock:
                    me = next(self.ids)
                try:
                    self.one(c, r, me, k)
                except Failed as e:
                    self.count[e.args[0]] += 1
                    if e.args[0] not in ("40001", "40P01"):
                        raise RuntimeError(f"SQLSTATE {e.args[0]}")
                    c.q("ROLLBACK")
        except Exception as e:
            self.trouble.append(f"session {k}: {e!r}")
            self.stop = True
        with self.lock:
            self.running.pop(k, None)

    def cycle(self):
        """A shortest cycle of the graph, [(transaction, why it comes before the next)]; None: none."""
        after = collections.defaultdict(dict)

        def edge(a, b, why):
            if a != b and a != 0:
                after[a].setdefault(b, why)

        for g, reads in self.reads.items():
            for me, seen in reads:
                for v, w in self.added[g].items():
                    if v in seen:
                        edge(w, me, f"it added row {v} to group {g}, which the next saw")
                    elif w != 0:
                        edge(me, w, f"it didn't see row {v} in group {g}, which the next added")
                for v, w in self.left[g].items():
                    if v in seen:
                        edge(me, w, f"it saw row {v} in group {g}, which the next took out")
                    else:
                        edge(w, me, f"it took row {v} out of group {g}, which the next didn't see")
        # Peel off what nothing comes before; what stays has a cycle.
        nodes = set(after) | {b for x in after.values() for b in x}
        before = collections.Counter(b for x in after.values() for b in x)
        todo = [n for n in nodes if not before[n]]
        while todo:
            n = todo.pop()
            nodes.discard(n)
            for b in after.get(n, ()):
                before[b] -= 1
                if not before[b]:
                    todo.append(b)
        best = None
        for start in sorted(nodes)[:300]:
            came, queue = {start: None}, collections.deque([start])
            while queue and best != 2:
                n = queue.popleft()
                if start in after[n]:
                    path = [n]
                    while came[path[-1]] is not None:
                        path.append(came[path[-1]])
                    path.reverse()
                    if best is None or len(path) < len(best):
                        best = path
                    break
                for b in after[n]:
                    if b in nodes and b not in came:
                        came[b] = n
                        queue.append(b)
        return best and [(n, after[n][best[(i + 1) % len(best)]]) for i, n in enumerate(best)]

    def settle(self, last=False):
        """The groups of rounds no running transaction can touch are done with: what was read there
        and can't be is an anomaly too (a row nobody committed, a row missing that nobody took
        out), and they are let go. (A plan stays in one round: no cycle leads through two. Asked
        earlier, a commit another session just made but hasn't noted would look like one.)"""
        over = min([self.base, *self.running.values()]) if not last else self.base + self.width
        for g in sorted(g for g in self.added if g < over):
            for me, seen in self.reads[g]:
                strange = seen - self.added[g].keys()
                if strange:
                    return [(me, f"saw rows {sorted(strange)[:5]} in group {g}, which no committed transaction put there")]
                gone = [v for v, w in self.added[g].items() if w == 0 and v not in seen and v not in self.left[g]]
                if gone:
                    return [(me, f"didn't see rows {gone[:5]} of group {g}, which were there from the start and nobody took out")]
            for d in (self.reads, self.added, self.left, self.free):
                d.pop(g, None)
        return None

    def run(self):
        c = Conn(self.a)
        self.a.prepared = c.q("SHOW max_prepared_transactions")[0][0] != "0"
        if self.a.shape == "prepared" and not self.a.prepared:
            raise SystemExit("--shape prepared needs max_prepared_transactions > 0")
        self.setup(c)
        self.round(c)
        threads = [threading.Thread(target=self.session, args=(k,)) for k in range(self.a.sessions)]
        [t.start() for t in threads]
        end, found, began = time.time() + self.a.seconds, None, time.time()
        while time.time() < end and not self.stop and not found:
            time.sleep(min(self.a.round, max(0.0, end - time.time())))
            self.round(c)
            with self.lock:
                found = self.cycle() or self.settle()
        self.stop = True
        [t.join() for t in threads]
        found = found or self.cycle() or self.settle(last=True)
        secs = time.time() - began
        done = sum(self.count[k] for k in ("read write", "read only", "deferrable"))
        refused = self.count["40001"]
        print(
            f"port {self.a.port} seed {self.a.seed} shape {self.a.shape}: {'ANOMALY' if found else 'serializable'}, {done} committed in {secs:.0f} s, "
            f"{refused} refused ({100 * refused / max(1, done + refused):.1f} %), {dict(self.count)}"
        )
        for n, why in found or ():
            print(f"  transaction {n} ({self.what.get(n)})\n    comes before the next: {why}" if len(found) > 1 else f"  transaction {n} ({self.what.get(n)}) {why}")
        for x in self.trouble:
            print("  TROUBLE", x)
        if self.a.farm:
            with open(self.a.farm, "a") as f:
                if found:
                    f.write(json.dumps(dict(bucket="anomaly", shape=self.a.shape, cycle=[[n, self.what.get(n), why] for n, why in found])) + "\n")
                for x in self.trouble:
                    f.write(json.dumps(dict(bucket="broke", shape=self.a.shape, what=x)) + "\n")
            print(json.dumps(dict(area="serializable", counts=dict(queries=done, refused=refused))))
        c.q(f"DROP TABLE {self.t}")
        return 1 if found else 2 if self.trouble else 0


# How `orders` reads: the index, the condition on keys lo to hi, and whether it asks for one key.
ORDERS = {
    "seq": (None, "k BETWEEN {lo} AND {hi}", False),
    "btree": ("USING btree (k)", "k BETWEEN {lo} AND {hi}", False),
    "btree eq": ("USING btree (k)", "k = {lo}", True),
    "include": ("USING btree (k) INCLUDE (v)", "k BETWEEN {lo} AND {hi}", False),
    "partial": ("USING btree (k) WHERE v < 100", "k BETWEEN {lo} AND {hi} AND v < 100", False),
    "expression": ("USING btree ((k + 0))", "(k + 0) BETWEEN {lo} AND {hi}", False),
    "hash": ("USING hash (k)", "k = {lo}", True),
    "gist": ("USING gist (p)", "p <@ box '(({lo},-1),({hi},1))'", False),
    "spgist": ("USING spgist (p)", "p <@ box '(({lo},-1),({hi},1))'", False),
    "gin": ("USING gin (a)", "a && ARRAY(SELECT generate_series({lo}, {hi}))", False),
    "gin, no pending list": ("USING gin (a) WITH (fastupdate = off)", "a @> ARRAY[{lo}]", True),
    "brin": ("USING brin (k)", "k BETWEEN {lo} AND {hi}", False),
}


class Orders:
    """The shape `orders`: rows (id, k, v), k from 0 to 7, the other columns follow k."""

    def __init__(self, a):
        self.a, self.r, self.count = a, random.Random(f"orders/{a.seed}"), collections.Counter()

    def steps(self, one_key):
        r, out = self.r, []
        for _ in range(r.randint(2, 5)):
            lo, k, ident = r.randrange(8), r.randrange(8), r.randint(1, 8)
            hi = lo if one_key else min(7, lo + r.randrange(4))
            kind = r.choices(("read", "row", "insert", "move", "bump", "delete", "move row"), (42, 8, 18, 14, 8, 5, 5))[0]
            out.append((kind, dict(lo=lo, hi=hi, k=k, id=ident)))
        return out

    def sql(self, kind, x, where, new):
        to = "k = {k}, p = point({k}, 0), a = ARRAY[{k}]"
        return {
            "read": "SELECT id, k, v FROM {t} WHERE " + where,
            "row": "SELECT id, k, v FROM {t} WHERE id = {id}",
            "insert": "INSERT INTO {t} VALUES ({new}, {k}, 0, point({k}, 0), ARRAY[{k}])",
            "move": "UPDATE {t} SET " + to + " WHERE " + where,
            "bump": "UPDATE {t} SET v = v + 1 WHERE " + where,
            "delete": "DELETE FROM {t} WHERE " + where,
            "move row": "UPDATE {t} SET " + to + " WHERE id = {id}",
        }[kind].format(t=self.t, new=new, **x)

    @staticmethod
    def model(rows, kind, x, new):
        """The statement on `rows` ({id: (k, v)}), changed in place; what it reads."""
        hit = [x["id"]] if kind in ("row", "move row") else [i for i, (k, _) in rows.items() if x["lo"] <= k <= x["hi"]]
        hit = [i for i in hit if i in rows]
        if kind in ("read", "row"):
            return {(i, *rows[i]) for i in hit}
        if kind == "insert":
            rows[new] = (x["k"], 0)
            return None
        for i in hit:
            k, v = rows.pop(i)
            if kind != "delete":
                rows[i] = (k, v + 1) if kind == "bump" else (x["k"], v)
        return None

    def play(self, c, fresh):
        """One list; the story when no serial order explains it."""
        name = self.r.choice(list(ORDERS))
        index, where, one_key = ORDERS[name]
        self.t = f"ord_{os.getpid()}_{self.a.seed}_{list(ORDERS).index(name)}"
        if fresh(name):
            c[3].q(f"DROP TABLE IF EXISTS {self.t}; CREATE TABLE {self.t} (id int PRIMARY KEY, k int, v int, p point, a int[]) WITH (autovacuum_enabled = off)")
            if index:
                c[3].q(f"CREATE INDEX ON {self.t} {index}")
        c[3].q(f"DELETE FROM {self.t}; INSERT INTO {self.t} SELECT i, i % 8, 0, point(i % 8, 0), ARRAY[i % 8] FROM generate_series(1, 8) i")
        start = {i: (i % 8, 0) for i in range(1, 9)}
        plans = [self.steps(one_key) for _ in range(3)]
        order = [i for i in range(3) for _ in range(len(plans[i]) + 2)]
        self.r.shuffle(order)
        at, state, did, story = [0] * 3, [None] * 3, [[] for _ in range(3)], []
        for new, i in enumerate(order, 100):
            step, at[i] = at[i], at[i] + 1
            if state[i]:
                continue
            last = step > len(plans[i])
            sql = "BEGIN ISOLATION LEVEL SERIALIZABLE" if not step else "COMMIT" if last else self.sql(*plans[i][step - 1], where, new)
            try:
                rows = c[i].q(sql)
                got = "" if not rows else sorted(tuple(map(int, x)) for x in rows)
                if last:
                    state[i] = "committed"
                elif step:
                    did[i].append((*plans[i][step - 1], new, set(got)))
            except Failed as e:
                state[i] = got = e.args[0]
                if got not in ("40001", "40P01", "55P03"):
                    raise RuntimeError(f"SQLSTATE {got} for {sql}")
                c[i].q("ROLLBACK")
            story.append(f"{i}: {sql} {got}")
        self.count.update(state)
        left = {int(i): (int(k), int(v)) for i, k, v in c[3].q(f"SELECT id, k, v FROM {self.t}")}
        for perm in itertools.permutations([i for i in range(3) if state[i] == "committed"]):
            rows = dict(start)
            if all(self.model(rows, kind, x, new) in (None, got) for i in perm for kind, x, new, got in did[i]) and rows == left:
                return None
        return [f"{name}, {[i for i in range(3) if state[i] == 'committed']} committed, no order gives this"] + story + [f"the table: {sorted(left.items())}"]

    def run(self):
        c = [Conn(self.a) for _ in range(4)]
        for x in c:
            x.q("SET client_min_messages = error; SET lock_timeout = '25ms'; SET enable_seqscan = off")
        played = collections.Counter()

        def fresh(name):
            played[name] += 1
            return played[name] % 50 == 1

        found, trouble, end = None, None, time.time() + self.a.seconds
        try:
            while time.time() < end and not found:
                found = self.play(c, fresh)
        except Exception as e:
            trouble = repr(e)
        n = sum(played.values())
        print(f"port {self.a.port} seed {self.a.seed} shape orders: {'ANOMALY' if found else 'serializable'}, {n} lists, {dict(self.count)}")
        for x in found or ():
            print("  ", x)
        if trouble:
            print("  TROUBLE", trouble)
        if self.a.farm:
            with open(self.a.farm, "a") as f:
                if found or trouble:
                    f.write(json.dumps(dict(bucket="anomaly" if found else "broke", shape="orders", what=found or trouble)) + "\n")
            print(json.dumps(dict(area="serializable", counts=dict(queries=self.count["committed"], refused=self.count["40001"]))))
        if not trouble:
            for i in range(len(ORDERS)):
                c[3].q(f"DROP TABLE IF EXISTS ord_{os.getpid()}_{self.a.seed}_{i}")
        return 1 if found else 2 if trouble else 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("port", type=int)
    p.add_argument("--seconds", type=float, default=60)
    p.add_argument("--seed", default="1")
    p.add_argument("--sessions", type=int, default=8)
    p.add_argument("--round", type=float, default=0.25, help="seconds a set of groups is used")
    p.add_argument("--shape", default="mixed", choices=SHAPES)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--user", default="postgres")
    p.add_argument("--db", default="postgres")
    p.add_argument("--password", default="pw")
    p.add_argument("--farm")
    a = p.parse_args()
    if a.farm:
        a.shape = random.Random(a.seed).choice(SHAPES)
    sys.exit((Orders if a.shape == "orders" else Stress)(a).run())


main()
