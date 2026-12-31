"""Schedules for area `keptrights` of run.py: plans kept across other sessions' DDL, and what must end them.

One session changes rights, policies, owners, roles, memberships, functions and what names mean, one does DDL on objects no statement
here reads (which leaves plans valid), and one or two readers ask the same statements over and over: prepared ones, unnamed ones sent
again (`@`: the extended protocol, conn.py) and plain ones, before, between and after the changes. A plan from before a change that is
used after it answers otherwise than 18.6."""

# What readers ask, each several times in a schedule.
ASK = ["SELECT * FROM rw", "SELECT * FROM rx", "SELECT * FROM rwv", "SELECT * FROM rxi", "SELECT id FROM rx WHERE a > 0", "SELECT rw.id, rx.a FROM rw JOIN rx USING (id)", "SELECT count(*) FROM ry", "SELECT rex(1)", "SELECT rdf(1)", "SELECT rpl(1)",
       "UPDATE rx SET a=a+1 WHERE id=1 RETURNING *", "UPDATE rw SET a=a+1 WHERE id=1 RETURNING *", "UPDATE rwv SET a=a+1 WHERE id=3 RETURNING *", "UPDATE rxi SET a=a+1 WHERE id=2 RETURNING *", "DELETE FROM rw WHERE id=4 RETURNING *", "INSERT INTO rw VALUES (1,9,'rvu') ON CONFLICT (id) DO UPDATE SET a=excluded.a RETURNING *",
       "SELECT * FROM rw WHERE EXISTS (SELECT FROM rx WHERE rx.id=rw.id)", "SELECT krf(1)", "SELECT id, krf(id) FROM rx", "SELECT krs(2)", "SELECT * FROM krv", "SELECT current_user, count(*) FROM rw", "SELECT a FROM kro WHERE id=1", "SELECT kro.a, rx.a FROM kro JOIN rx USING (id)"]
SETUP = ["CREATE FUNCTION krf(i int) RETURNS int LANGUAGE sql STABLE AS 'SELECT i + 1'", "CREATE FUNCTION krs(i int) RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT count(*) + i FROM rw'", "ALTER FUNCTION krs(int) OWNER TO rvo", "CREATE VIEW krv AS SELECT id, krf(a) a FROM rw", "ALTER VIEW krv OWNER TO rvo", "GRANT ALL ON krv TO rvu, rvp",
         "CREATE SCHEMA k1", "CREATE SCHEMA k2", "CREATE TABLE k1.kro (id int, a text)", "CREATE TABLE k2.kro (id int, a text)", "INSERT INTO k1.kro VALUES (1,'k1')", "INSERT INTO k2.kro VALUES (1,'k2')", "GRANT USAGE ON SCHEMA k1, k2 TO rvu, rvp", "GRANT SELECT ON k1.kro, k2.kro TO rvu, rvp",
         "CREATE TABLE far (id int, a int)", "CREATE TABLE far2 (id int PRIMARY KEY, b text)", "CREATE VIEW farv AS SELECT * FROM far", "CREATE FUNCTION farf(int) RETURNS int LANGUAGE sql AS 'SELECT 4'"]
# (Roles are the server's, not the database's: as before every schedule.)
ROLES = ["ALTER ROLE rvu NOBYPASSRLS INHERIT NOSUPERUSER", "ALTER ROLE rvp NOBYPASSRLS INHERIT NOSUPERUSER", "ALTER ROLE rvo NOBYPASSRLS INHERIT NOSUPERUSER", "REVOKE rvo FROM rvu", "REVOKE rvp FROM rvu", "REVOKE rvo FROM rvp", "REVOKE rvu FROM rvp"]
# What must end a plan (besides group `w` of statements.py).
CHANGE = ["GRANT rvo TO rvu", "REVOKE rvo FROM rvu", "GRANT rvp TO rvu", "REVOKE rvp FROM rvu", "GRANT rvo TO rvu WITH INHERIT FALSE", "ALTER ROLE rvu BYPASSRLS", "ALTER ROLE rvu NOBYPASSRLS", "ALTER ROLE rvu NOINHERIT", "ALTER ROLE rvu INHERIT", "ALTER ROLE rvu SUPERUSER", "ALTER ROLE rvu NOSUPERUSER", "ALTER ROLE rvo BYPASSRLS", "ALTER ROLE rvo NOBYPASSRLS",
          "CREATE OR REPLACE FUNCTION krf(i int) RETURNS int LANGUAGE sql STABLE AS 'SELECT i + 100'", "CREATE OR REPLACE FUNCTION krf(i int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT i + 200'", "CREATE OR REPLACE FUNCTION krf(i int) RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN RETURN i + 300; END'", "ALTER FUNCTION krf(int) STRICT", "ALTER FUNCTION krf(int) SECURITY DEFINER", "REVOKE EXECUTE ON FUNCTION krf(int) FROM PUBLIC", "GRANT EXECUTE ON FUNCTION krf(int) TO rvu",
          "ALTER FUNCTION krs(int) OWNER TO rvp", "ALTER FUNCTION krs(int) SECURITY INVOKER", "CREATE OR REPLACE FUNCTION krs(i int) RETURNS bigint LANGUAGE sql SECURITY DEFINER AS 'SELECT sum(a) + i FROM rw'", "ALTER FUNCTION krs(int) SET row_security = off", "ALTER FUNCTION krs(int) SET search_path = k1", "ALTER VIEW krv OWNER TO rvp", "ALTER VIEW krv SET (security_invoker = true)", "CREATE OR REPLACE VIEW krv AS SELECT id, a + 1000 a FROM rw",
          "ALTER TABLE k1.kro RENAME TO krz", "ALTER TABLE k1.kro SET SCHEMA k2", "ALTER SCHEMA k1 RENAME TO k3", "DROP TABLE k1.kro", "REVOKE USAGE ON SCHEMA k1 FROM rvu", "REVOKE SELECT ON k1.kro FROM rvu", "GRANT USAGE ON SCHEMA k1 TO rvu", "ALTER TABLE rw NO FORCE ROW LEVEL SECURITY", "ALTER TABLE rw FORCE ROW LEVEL SECURITY; ALTER TABLE rw OWNER TO rvu", "ALTER POLICY rp ON rw USING (krf(a) < 4)", "CREATE POLICY rq ON rw USING (EXISTS (SELECT FROM rx WHERE rx.id = rw.id))",
          "ALTER TABLE rx ADD c int DEFAULT 7", "ALTER TABLE rx DROP b", "ALTER TABLE rx ALTER a TYPE bigint", "CREATE INDEX kri ON rx (a)", "ALTER TABLE rx ADD CONSTRAINT krc CHECK (a > -5)", "GRANT SELECT ON rw TO PUBLIC"]
# DDL that touches nothing a statement here reads.
FAR = ["CREATE TEMP TABLE kt$ (a int)", "CREATE TEMP TABLE kt$ (a int); DROP TABLE kt$", "ALTER TABLE far ADD c$ int", "ALTER TABLE far ALTER a TYPE bigint", "CREATE INDEX ON far (a)", "ALTER TABLE far2 RENAME b TO b$", "CREATE TABLE farn$ (a int)", "CREATE TABLE farn$ (a int); DROP TABLE farn$", "CREATE OR REPLACE VIEW farv AS SELECT * FROM far", "GRANT SELECT ON far TO rvu", "GRANT ALL ON far2 TO rvp",
       "ALTER TABLE far ENABLE ROW LEVEL SECURITY", "CREATE POLICY fp$ ON far USING (true)", "ALTER TABLE far OWNER TO rvp", "CREATE OR REPLACE FUNCTION farf(int) RETURNS int LANGUAGE sql AS 'SELECT 5'", "COMMENT ON TABLE far IS 'c$'", "CREATE TYPE fart$ AS ENUM ('a')", "CREATE SCHEMA fars$", "CREATE SEQUENCE farq$", "ANALYZE far", "VACUUM far2", "TRUNCATE far", "CREATE FUNCTION farg$() RETURNS int LANGUAGE sql AS 'SELECT 1'"]


def plan(R, ddl, isolation=""):
    """(each session's statements, the order the sessions get their turns in)"""
    def few(l, n):
        return [R.choice(l) for _ in range(n)]

    def with_block(st, p):
        st = [x for q in st for x in q.split("; ")]
        if R.random() < p and not any(x.startswith("VACUUM") for x in st):
            return ["BEGIN", *st, "COMMIT" if R.random() < .85 else "ROLLBACK"]
        return st

    change, far, num = [], [], 0
    for _ in range(R.randint(1, 4)):
        change += with_block([R.choice(CHANGE if R.random() < .6 else ddl).replace("$", str(R.randrange(1, 9)))], .35)
    for _ in range(R.randint(2, 7)):
        num += 1
        far += with_block([R.choice(FAR).replace("$", str(num))], .2)
    out, orders = [change, far], []
    for i in range(R.choice([1, 1, 2])):
        asked, q = R.sample(ASK, R.choice([1, 2, 2, 3])), [f"SET ROLE {R.choice(['rvu', 'rvu', 'rvu', 'rvp', 'rvo'])}", R.choice(["SET search_path = k1, public", "SET search_path = k1, k2, public", "SET search_path = public, k2, k1"])]
        if R.random() < .3:
            q.append("SET plan_cache_mode = " + R.choice(["force_generic_plan", "force_custom_plan"]))
        how = [R.choice(["EXECUTE ks%d", "@", ""]) for _ in asked]
        q += [f"PREPARE ks{j} AS {a}" for j, (a, h) in enumerate(zip(asked, how)) if h.startswith("EXECUTE")]
        ask = [h % j if h.startswith("EXECUTE") else h + a for j, (a, h) in enumerate(zip(asked, how))]
        q += [x for x in ask for _ in range(2)]
        body = few(ask, R.randint(4, 12))
        for _ in range(R.choice([0, 0, 1, 1, 2])):
            body.insert(R.randrange(len(body)), R.choice(["SET ROLE rvu", "SET ROLE rvp", "SET ROLE rvo", "RESET ROLE", "SET search_path = k2, public", "SET search_path = k1, public", "SET row_security = off", "SET row_security = on", "SET SESSION AUTHORIZATION rvu", "RESET SESSION AUTHORIZATION"]))
        if R.random() < .3:
            body = ["BEGIN" + (isolation or R.choice(["", "", " ISOLATION LEVEL REPEATABLE READ"])), *body, "COMMIT"]
        orders.append((len(out), len(q)))
        out.append(q + body)
    first = [i for i, n in orders for _ in range(n)]  # (Plans are made before anything changes.)
    return out, first + [R.randrange(len(out)) for _ in range(sum(map(len, out)) * 2)]
