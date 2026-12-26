"""PyMySQL and mysql-connector-python (with libmysqlclient): types, errors, cursors, LOCAL INFILE, prepared statements."""
import sys, os, tempfile, pymysql, pymysql.cursors, mysql.connector as mc
host, port = sys.argv[1], int(sys.argv[2]); at = dict(host=host, port=port, user="driver", password="p@ss:w/ord", database=sys.argv[3])
def show(name, v): print(name, repr(v))
def err(name, f, kinds=(pymysql.Error, mc.Error)):
    try: f(); show(name, "no error")
    except kinds as e: show(name, (type(e).__name__, *([e.errno, e.sqlstate, e.msg] if isinstance(e, mc.Error) else e.args)))
err("wrong password", lambda: pymysql.connect(**{**at, "password": "no"}))
c = pymysql.connect(**at, charset="utf8mb4", local_infile=True, client_flag=pymysql.constants.CLIENT.MULTI_STATEMENTS); k = c.cursor()
k.execute("SELECT * FROM types ORDER BY id"); show("description", k.description); [show("row", r) for r in k.fetchall()]
k.execute("SELECT %s, %s, %s, HEX(%s)", (1, "é😀'\\", None, b"\x00\xff")); show("params", k.fetchall()); show("many", (k.executemany("INSERT INTO many VALUES (%s, %s)", [(n, f"r{n}") for n in range(10000, 10500)]), k.rowcount, k.lastrowid))
err("duplicate", lambda: k.execute("INSERT INTO many VALUES (10000, '')")); err("missing", lambda: k.execute("SELECT * FROM nope")); err("null", lambda: k.execute("INSERT INTO many VALUES (NULL, '')")); c.rollback(); k.execute("SELECT COUNT(*) FROM many WHERE id >= 10000"); show("rolled back", k.fetchone())
k.execute("SELECT 1; SELECT 2, 3"); show("first", k.fetchall()); k.nextset(); show("second", k.fetchall()); show("more", k.nextset())
u = c.cursor(pymysql.cursors.SSCursor); u.execute("WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT i FROM n"); show("unbuffered", (u.fetchone(), u.fetchmany(3), len(u.fetchall()))); u.close()
c.begin(); k.execute("CREATE TEMPORARY TABLE inf (a INT, b VARCHAR(20))"); f = tempfile.NamedTemporaryFile("w", suffix=".csv", delete=False); f.write('1,"x, y"\n2,\\N\n3,"é"\n'); f.close()
def load(): k.execute(f"LOAD DATA LOCAL INFILE '{f.name}' INTO TABLE inf CHARACTER SET utf8mb4 FIELDS TERMINATED BY ',' OPTIONALLY ENCLOSED BY '\"'"); k.execute("SELECT * FROM inf ORDER BY a"); show("loaded", k.fetchall())
err("infile", load); os.unlink(f.name); c.ping(); c.select_db("information_schema"); k.execute("SELECT DATABASE()"); show("selected", k.fetchone()); c.close()
for pure in (False, True):
    m = mc.connect(**at, use_pure=pure); k = m.cursor(prepared=pure); show("connector", ("pure" if pure else "libmysqlclient")); k.execute(f"SELECT {'id, ti, bi, bu, de, db, da, dt, tm, vc, bl, js' if pure else '*'} FROM types ORDER BY id"); [show("row", r) for r in k.fetchall()]  # (Its pure binary protocol can't read a YEAR, from MySQL either.)
    k.execute("SELECT %s, %s, %s", (1.5, "é", None)); show("params", k.fetchall()); err("duplicate", lambda: k.execute("INSERT INTO types (vc) VALUES ('')")); m.rollback(); m.cmd_reset_connection(); m.close()
z = mc.connect(**at, compress=True); k = z.cursor(); k.execute("SELECT REPEAT('ab', 50000)"); show("compressed", len(k.fetchone()[0])); z.close()
err("wrong password", lambda: mc.connect(**{**at, "password": "no"}))
