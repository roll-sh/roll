-- same-name-collations.sql: does this database have two collations of one name in different schemas, and what uses such a name? Run it in each database:
--   psql -d <database> -f same-name-collations.sql
-- It only reads. Builds before names format 2 (cand/a367-57) kept a collation by its bare name, and took a collation somebody made before a built-in one, the oldest first, whatever its schema:
--   * a column, index, domain, range or attribute, and an expression that names one, may compare by the wrong collation: other rows for =, another order, a unique index that takes a duplicate or refuses a new value;
--   * DROP COLLATION .. CASCADE, DROP SCHEMA .. CASCADE and DROP OWNED BY .. CASCADE of ONE of them take the columns of the OTHER with them, and their data. What is lost so can only come back from a backup.
-- EMPTY LISTS DON'T CLEAR A DATABASE IN WHICH A COLLATION WAS RENAMED (ALTER COLLATION .. RENAME TO): its columns kept the old name, and compare by another collation of that name or, where there is none, by the default one.
-- RENAME IT BACK BEFORE the server runs a build with the cure (and SET SCHEMA back what was moved): ALTER COLLATION s.new RENAME TO old; its columns and expressions then mean it again, and the upgrade keeps that. After the upgrade renaming back mends
-- nothing. (Not where another collation has the old name by now.) What was written meanwhile was compared by the other one: REINDEX the unique indexes over it, which finds duplicates, and compute STORED columns again (REPAIR, b).
--
-- Where the lists name anything:
--   1. Before the server runs a build with the cure: don't drop any of these collations, their schemas or their owner's things with CASCADE, and don't rename one, but to give it back the name it had.
--   2. After the change to such a build everything stays with the collation the old build used for it, which needn't be the one it was declared with. That build's log names each doubtful one when it opens the database.
--      Give each its right one FIRST, by the steps at the end of this file (REPAIR). Only then drop or rename one of the two: a CASCADE before that takes the columns on the new build too, a whole partitioned table by its key.
--      Look before: DROP COLLATION or DROP SCHEMA without CASCADE names what still depends on it, and takes nothing.
--   3. pg_dump of the old build writes the collation it uses, not the one that was meant: a restored dump has the same mistake.
-- The first query gives each group, the one in use first: once it is dropped the next one is. `they differ`: only then can answers and unique indexes be wrong already; the loss by CASCADE doesn't need it.

SET search_path = pg_catalog;
\echo 'Collations of one name in several schemas (a build before the cure uses the first one for all of them):'
SELECT c.collname AS name, string_agg(format('%I.%I (oid %s, %s%s)', n.nspname, c.collname, c.oid, CASE c.collprovider WHEN 'i' THEN 'icu ' WHEN 'c' THEN 'libc ' WHEN 'b' THEN 'builtin ' ELSE '' END || coalesce(c.colllocale, c.collcollate, ''), CASE WHEN c.collisdeterministic THEN '' ELSE ', not deterministic' END), '; ' ORDER BY c.oid < 16384, c.oid) AS "collations, the one in use first",
  count(DISTINCT (c.collprovider, coalesce(c.colllocale, c.collcollate, ''), coalesce(c.collctype, ''), c.collisdeterministic, coalesce(c.collicurules, ''))) > 1 AS "they differ"
FROM pg_collation c JOIN pg_namespace n ON n.oid = c.collnamespace
GROUP BY c.collname HAVING count(DISTINCT c.collnamespace) > 1 AND bool_or(c.oid >= 16384) ORDER BY 1;

\echo 'What has a collation of such a name (columns, indexes, partition keys, domains: at risk of both; a range type only compares wrongly; CASCADE takes the columns of a domain, and of an array of it, too):'
WITH same AS (SELECT c.oid, c.collname FROM pg_collation c WHERE c.collname IN (SELECT collname FROM pg_collation GROUP BY collname HAVING count(DISTINCT collnamespace) > 1 AND bool_or(oid >= 16384)))
SELECT 'column' AS kind, format('%I.%I.%I', n.nspname, r.relname, a.attname) AS object, s.collname AS collation, format_type(a.atttypid, a.atttypmod) AS its_type, CASE WHEN r.relkind IN ('r', 'm') THEN nullif(r.reltuples, -1)::bigint END AS about_rows
FROM pg_attribute a JOIN pg_class r ON r.oid = a.attrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = a.attcollation WHERE r.relkind IN ('r', 'p', 'm', 'v', 'f', 'c') AND a.attnum > 0 AND NOT a.attisdropped AND r.oid >= 16384
UNION ALL SELECT 'index', format('%I.%I', n.nspname, r.relname), s.collname, NULL, NULL FROM pg_index i JOIN pg_class r ON r.oid = i.indexrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = ANY (i.indcollation::oid[]) WHERE r.oid >= 16384
UNION ALL SELECT 'partition key', format('%I.%I', n.nspname, r.relname), s.collname, NULL, NULL FROM pg_partitioned_table p JOIN pg_class r ON r.oid = p.partrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = ANY (p.partcollation::oid[])
UNION ALL SELECT 'domain', format('%I.%I', n.nspname, t.typname), s.collname, NULL, NULL FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace JOIN same s ON s.oid = t.typcollation WHERE t.typtype = 'd' AND t.oid >= 16384
UNION ALL SELECT 'range type', format('%I.%I', n.nspname, t.typname), s.collname, NULL, NULL FROM pg_range g JOIN pg_type t ON t.oid = g.rngtypid JOIN pg_namespace n ON n.oid = t.typnamespace JOIN same s ON s.oid = g.rngcollation
ORDER BY 1, 2, 3;

-- (By the definition as it is printed: a function's body may only mention the word.)
\echo 'What names such a collation in an expression (compared by the wrong one; STORED values stay wrong: REPAIR, b):'
WITH same AS (SELECT collname FROM pg_collation GROUP BY collname HAVING count(DISTINCT collnamespace) > 1 AND bool_or(oid >= 16384)),
e AS (SELECT CASE a.attgenerated WHEN 's' THEN 'STORED generated column' WHEN 'v' THEN 'generated column' ELSE 'default' END AS kind, format('%s.%I', d.adrelid::regclass, a.attname) AS object, pg_get_expr(d.adbin, d.adrelid) AS def FROM pg_attrdef d JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum
UNION ALL SELECT 'constraint', format('%s %I', CASE WHEN conrelid <> 0 THEN conrelid::regclass::text ELSE contypid::regtype::text END, conname), pg_get_constraintdef(oid) FROM pg_constraint WHERE contype IN ('c', 'x')
UNION ALL SELECT 'index', indexrelid::regclass::text, pg_get_indexdef(indexrelid) FROM pg_index WHERE indexrelid >= 16384
UNION ALL SELECT 'view', oid::regclass::text, pg_get_viewdef(oid) FROM pg_class WHERE relkind IN ('v', 'm') AND oid >= 16384
UNION ALL SELECT 'policy', format('%s %I', polrelid::regclass, polname), concat(pg_get_expr(polqual, polrelid), ' ', pg_get_expr(polwithcheck, polrelid)) FROM pg_policy
UNION ALL SELECT 'trigger', format('%s %I', tgrelid::regclass, tgname), pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal
UNION ALL SELECT 'function', p.oid::regprocedure::text, coalesce(pg_get_function_sqlbody(p.oid), p.prosrc) FROM pg_proc p WHERE p.oid >= 16384)
SELECT e.kind, e.object, s.collname, e.def FROM e JOIN same s ON e.def ~* ('collate\s+(("([^"]|"")+"|[^\s".]+)\.)?"?' || regexp_replace(quote_ident(s.collname), '([^[:alnum:]_])', '\\\1', 'g') || '"?(\W|$)') ORDER BY 1, 2;

-- (Their expression needn't name one: `w bool GENERATED ALWAYS AS (v = 'a') STORED` over such a column v has values the wrong collation gave.)
\echo 'STORED generated columns of a table that has a column with such a collation (where the expression reads it, the values may be wrong: REPAIR, c):'
WITH same AS (SELECT c.oid, c.collname FROM pg_collation c WHERE c.collname IN (SELECT collname FROM pg_collation GROUP BY collname HAVING count(DISTINCT collnamespace) > 1 AND bool_or(oid >= 16384)))
SELECT 'STORED generated column' AS kind, format('%s.%I', g.attrelid::regclass, g.attname) AS object, string_agg(DISTINCT s.collname || ' of ' || quote_ident(a.attname), ', ') AS reads, pg_get_expr(d.adbin, d.adrelid) AS def
FROM pg_attribute g JOIN pg_attrdef d ON d.adrelid = g.attrelid AND d.adnum = g.attnum JOIN pg_attribute a ON a.attrelid = g.attrelid AND a.attnum > 0 AND NOT a.attisdropped JOIN same s ON s.oid = a.attcollation
WHERE g.attgenerated = 's' AND NOT g.attisdropped GROUP BY g.attrelid, g.attname, pg_get_expr(d.adbin, d.adrelid) ORDER BY 2;

-- Another thing that doesn't restore. Builds before cand/a371-23 took citext under GiST in an exclusion constraint, `EXCLUDE USING gist (c WITH =)`: btree_gist's class there is text's and doesn't have citext's `=`.
-- PostgreSQL and the builds after refuse it (42809), so a dump of the constraint doesn't load; the table and its rows do. In its place: EXCLUDE USING gist (lower(c::text) WITH =), beside other keys as before, or EXCLUDE USING btree (c WITH =).
-- (Not gist over (c::text): that takes 'a' beside 'A'.)
\echo 'Exclusion constraints over citext by GiST or SP-GiST (their dump is refused when it is loaded; an expression may be harmless, like (c::text): look at it):'
WITH RECURSIVE ci AS (SELECT oid FROM pg_type WHERE typname = 'citext' UNION SELECT t.oid FROM pg_type t JOIN ci ON t.typbasetype = ci.oid)
SELECT k.conrelid::regclass, k.conname, pg_get_constraintdef(k.oid), bool_or(c.attnum IS NULL) AS "an expression: look at it"
FROM pg_constraint k JOIN pg_index x ON x.indexrelid = k.conindid JOIN pg_class i ON i.oid = k.conindid JOIN pg_am m ON m.oid = i.relam, generate_series(0, x.indnkeyatts - 1) g
LEFT JOIN LATERAL (SELECT * FROM pg_attribute c WHERE c.attrelid = x.indrelid AND c.attnum = (x.indkey::int2[])[g]) c ON true
WHERE k.contype = 'x' AND m.amname IN ('gist', 'spgist') AND (c.atttypid IN (SELECT oid FROM ci) OR ((x.indkey::int2[])[g] = 0 AND EXISTS (SELECT FROM pg_attribute q WHERE q.attrelid = x.indrelid AND q.atttypid IN (SELECT oid FROM ci)) OR (x.indkey::int2[])[g] = 0 AND pg_get_constraintdef(k.oid) ~ 'citext'))
GROUP BY 1, 2, 3 ORDER BY 1, 2;

-- REPAIR, on a build with the cure. b.x stands for the right collation, a.x for the one the old build used. Each block in one transaction, in a quiet hour: ALTER TABLE .. TYPE locks the table, writes it again where it has to and builds the
-- column's indexes; a unique one can then find duplicates that the wrong collation let in. Have a backup.
--   a) A column, with its OWN type as the list has it, or varchar(9) becomes text and a domain is lost:
--        ALTER TABLE t ALTER v TYPE varchar(9) COLLATE b.x;
--      A foreign key's two columns must have the same collation where one is not deterministic (42P21 else): without the key, both, then the key again, which looks at every row:
--        BEGIN; ALTER TABLE c DROP CONSTRAINT c_v_fkey; ALTER TABLE t ALTER v TYPE text COLLATE b.x; ALTER TABLE c ALTER v TYPE text COLLATE b.x; ALTER TABLE c ADD CONSTRAINT c_v_fkey FOREIGN KEY (v) REFERENCES t (v); COMMIT;
--      It is refused where something else reads the column (a view, a policy, a trigger with WHEN or OF, a rule): drop that, ALTER, make it again as it was.
--        BEGIN; DROP POLICY p ON t; ALTER TABLE t ALTER v TYPE text COLLATE b.x; CREATE POLICY p ON t USING (v = 'a'); COMMIT;
--      (pg_get_viewdef, pg_get_triggerdef and pg_policies have the definitions. Keep a view's, a policy's and a trigger's rights, owner and ENABLE state.)
--   b) A STORED generated column whose expression NAMES one (`v = 'a' COLLATE b.x`): give the expression the right one with SET EXPRESSION if it names the wrong one now; every row has to be written again: UPDATE t SET v = v;
--   c) A STORED generated column that only READS such a column: the UPDATE isn't enough and the ALTER is refused. Drop it, ALTER, add it again, which computes every row (its indexes and constraints are to be made again too):
--        BEGIN; ALTER TABLE t DROP w; ALTER TABLE t ALTER v TYPE text COLLATE b.x; ALTER TABLE t ADD w bool GENERATED ALWAYS AS (v = 'a') STORED; COMMIT;
--   d) A partition key: no ALTER changes it. A new table beside it, the rows copied, which puts each in its right partition:
--        BEGIN; CREATE TABLE n (id int, v text COLLATE b.x) PARTITION BY LIST (v); CREATE TABLE n1 PARTITION OF n FOR VALUES IN ('a'); CREATE TABLE nd PARTITION OF n DEFAULT;
--        INSERT INTO n SELECT * FROM t; DROP TABLE t; ALTER TABLE n RENAME TO t; COMMIT;   (its indexes, constraints, triggers and rights before the COMMIT)
--   e) A domain: a new one, each column that is of it (domain, or an array of it) changed to that, then the old one's name:
--        BEGIN; CREATE DOMAIN d2 AS text COLLATE b.x; ALTER TABLE t ALTER v TYPE d2; DROP DOMAIN d; ALTER DOMAIN d2 RENAME TO d; COMMIT;   (with d's CHECKs, default and NOT NULL. DROP DOMAIN without CASCADE: it says what is still of it)
--   f) A composite type's attribute, where a column is of the type:
--        BEGIN; CREATE TYPE c2 AS (f text COLLATE b.x); ALTER TABLE t ALTER c TYPE c2 USING ROW((c).f)::c2; DROP TYPE c; ALTER TYPE c2 RENAME TO c; COMMIT;
--   g) An index, a view, a CHECK, a function whose definition names the wrong one: make it again with b.x written out.
--   Then run this file once more, and DROP COLLATION a.x without CASCADE: it is refused, and names what is left, or it is done.
