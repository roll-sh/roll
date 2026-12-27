"""Area `parsed`: statements by the extended protocol (`@`: Parse, Bind, Execute in one go, what every driver sends) and prepared ones, beside
other sessions' open DDL on the tables they read. 18.6 waits for the DDL in Parse and answers by the new definition."""
SETUP = ["CREATE TABLE pmt (id int PRIMARY KEY, a int, b text)", "INSERT INTO pmt VALUES (1,5,'x'),(2,6,'y'),(3,7,'z')", "CREATE TABLE pmu (id int PRIMARY KEY, c int)", "INSERT INTO pmu VALUES (1,10),(2,20)",
         "CREATE VIEW pmv AS SELECT id, b FROM pmt", "CREATE FUNCTION pmf(i int) RETURNS int LANGUAGE sql STABLE AS 'SELECT i + 1'",
         "CREATE TABLE pmp (id int, a int) PARTITION BY RANGE (id)", "CREATE TABLE pmp1 PARTITION OF pmp FOR VALUES FROM (0) TO (10)", "INSERT INTO pmp VALUES (1,1),(2,2)"]
ASK = ["SELECT * FROM pmt ORDER BY id", "TABLE pmu", "SELECT * FROM pmt WHERE id = 1 FOR UPDATE", "SELECT a FROM pmt ORDER BY id", "SELECT pmt.*, pmu.c FROM pmt JOIN pmu USING (id) ORDER BY pmt.id", "SELECT * FROM pmv ORDER BY id", "SELECT pmf(a) FROM pmt ORDER BY id",
       "UPDATE pmt SET b = b WHERE id = 1 RETURNING *", "INSERT INTO pmu SELECT max(id) + 1, 1 FROM pmu RETURNING *", "DELETE FROM pmu WHERE id = 99 RETURNING *", "SELECT * FROM pmp ORDER BY id", "SELECT row(pmt) FROM pmt ORDER BY id", "SELECT count(*) FROM pmt, pmu",
       "WITH x AS (SELECT * FROM pmt) SELECT * FROM x ORDER BY id", "SELECT (SELECT max(c) FROM pmu), pmt.* FROM pmt ORDER BY id"]
DDL = ["ALTER TABLE pmt ADD c$ int DEFAULT 7", "ALTER TABLE pmt DROP COLUMN a", "ALTER TABLE pmt DROP COLUMN IF EXISTS b CASCADE", "ALTER TABLE pmt ALTER a TYPE bigint", "ALTER TABLE pmt ALTER a TYPE text", "ALTER TABLE pmt RENAME a TO a$", "ALTER TABLE pmt RENAME TO pmt$",
       "ALTER TABLE pmu ADD d$ text", "ALTER TABLE pmu ALTER c TYPE numeric(8,2)", "DROP TABLE pmu", "DROP TABLE pmu; CREATE TABLE pmu (id int, c text, e int); INSERT INTO pmu VALUES (5,'n',1)", "CREATE OR REPLACE FUNCTION pmf(i int) RETURNS int LANGUAGE sql STABLE AS 'SELECT i + 100'",
       "DROP FUNCTION pmf(int); CREATE FUNCTION pmf(i int) RETURNS text LANGUAGE sql STABLE AS 'SELECT ''t'' || i'", "CREATE OR REPLACE VIEW pmv AS SELECT id, b, id * 2 AS d$ FROM pmt", "TRUNCATE pmu", "ALTER TABLE pmp ADD d$ int DEFAULT 3", "ALTER TABLE pmp DETACH PARTITION pmp1",
       "CREATE TABLE pmq$ PARTITION OF pmp FOR VALUES FROM ($0) TO ($9)", "LOCK TABLE pmt, pmu IN ACCESS EXCLUSIVE MODE", "ALTER TABLE pmt SET SCHEMA pg_temp", "CREATE INDEX ON pmt (id)", "ALTER TABLE pmt ADD CHECK (id < 50)"]


def plan(R, iso=""):
    """(each session's statements, the order the sessions get their turns in): one or two that change, one or two that ask"""
    out = []
    for i in range(R.choice([1, 1, 2])):
        st = []
        for k in range(R.randint(1, 3)):
            d = R.choice(DDL).replace("$", str(R.randrange(1, 9))).split("; ")
            st += ["BEGIN", *d, "COMMIT" if R.random() < .8 else "ROLLBACK"] if R.random() < .85 else d
        out.append(st)
    changing = len(out)
    for i in range(R.choice([1, 2, 2])):
        q, st = R.sample(ASK, R.choice([1, 2, 3])), []
        for j, a in enumerate(q):
            if R.random() < .25:
                st.append(f"PREPARE p{j} AS {a}")
                q[j] = f"EXECUTE p{j}"
            else:
                q[j] = R.choice(["@", "@", "@", ""]) + a
        body = [R.choice(q) for _ in range(R.randint(5, 12))]
        out.append(st + (["BEGIN" + (iso or R.choice(["", " ISOLATION LEVEL REPEATABLE READ"])), *body, "COMMIT"] if R.random() < .25 else body))
    order = [i for i in range(changing, len(out)) for _ in range(3)]
    return out, order + [R.randrange(len(out)) for _ in range(sum(map(len, out)) * 2)]
