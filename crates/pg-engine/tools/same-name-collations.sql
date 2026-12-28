-- same-name-collations.sql: does this database have two collations of one name in different schemas, and what uses one of them? Run it in each database:
--   psql -d <database> -f same-name-collations.sql
-- It only reads. Builds before names format 2 (cand/a367-57) kept a collation by its bare name and took the OLDEST one that has it, whatever its schema:
--   * a column, index, domain, range or attribute may compare by the wrong one: other rows for =, another order, a unique index that takes a duplicate or refuses a new value;
--   * DROP COLLATION .. CASCADE and DROP SCHEMA .. CASCADE of ONE of them take the columns of the OTHER with them, and their data.
-- The first query below gives each such group, the one in use first: once it is dropped the next one is. `they differ`: only then can answers and unique indexes be wrong already; the loss by CASCADE doesn't need it.
-- Where it names anything: DON'T drop any of those collations or their schemas with CASCADE before the server runs a build with the cure. What is lost so can only come back from a backup.
-- The columns of a table are told by the collation's NAME: which of the two was meant when the column was made, such a build doesn't know.

SET search_path = pg_catalog;
\echo 'Collations of one name in several schemas (a build before the cure uses the first one for all of them):'
SELECT c.collname AS name, string_agg(format('%I.%I (oid %s, %s%s)', n.nspname, c.collname, c.oid, CASE c.collprovider WHEN 'i' THEN 'icu ' WHEN 'c' THEN 'libc ' WHEN 'b' THEN 'builtin ' ELSE '' END || coalesce(c.colllocale, c.collcollate, ''), CASE WHEN c.collisdeterministic THEN '' ELSE ', not deterministic' END), '; ' ORDER BY c.oid) AS "collations, the one in use first",
  count(DISTINCT (c.collprovider, coalesce(c.colllocale, c.collcollate, ''), coalesce(c.collctype, ''), c.collisdeterministic, coalesce(c.collicurules, ''))) > 1 AS "they differ"
FROM pg_collation c JOIN pg_namespace n ON n.oid = c.collnamespace
GROUP BY c.collname HAVING count(DISTINCT c.collnamespace) > 1 AND bool_or(c.oid >= 16384) ORDER BY 1;

\echo 'What uses a collation of such a name (at risk of both):'
WITH same AS (SELECT c.oid, c.collname FROM pg_collation c WHERE c.collname IN (SELECT collname FROM pg_collation GROUP BY collname HAVING count(DISTINCT collnamespace) > 1 AND bool_or(oid >= 16384)))
SELECT 'column' AS kind, format('%I.%I.%I', n.nspname, r.relname, a.attname) AS object, s.collname AS collation, CASE WHEN r.relkind IN ('r', 'm') THEN greatest(r.reltuples, 0)::bigint END AS about_rows
FROM pg_attribute a JOIN pg_class r ON r.oid = a.attrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = a.attcollation WHERE r.relkind IN ('r', 'p', 'm', 'v', 'f', 'c') AND a.attnum > 0 AND NOT a.attisdropped AND r.oid >= 16384
UNION ALL SELECT 'index', format('%I.%I', n.nspname, r.relname), s.collname, NULL FROM pg_index i JOIN pg_class r ON r.oid = i.indexrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = ANY (i.indcollation::oid[]) WHERE r.oid >= 16384
UNION ALL SELECT 'partition key', format('%I.%I', n.nspname, r.relname), s.collname, NULL FROM pg_partitioned_table p JOIN pg_class r ON r.oid = p.partrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN same s ON s.oid = ANY (p.partcollation::oid[])
UNION ALL SELECT 'domain', format('%I.%I', n.nspname, t.typname), s.collname, NULL FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace JOIN same s ON s.oid = t.typcollation WHERE t.typtype = 'd' AND t.oid >= 16384
UNION ALL SELECT 'range type', format('%I.%I', n.nspname, t.typname), s.collname, NULL FROM pg_range g JOIN pg_type t ON t.oid = g.rngtypid JOIN pg_namespace n ON n.oid = t.typnamespace JOIN same s ON s.oid = g.rngcollation
ORDER BY 1, 2, 3;

-- Another thing that doesn't restore. Builds before cand/a371-23 took citext under GiST in an exclusion constraint, `EXCLUDE USING gist (c WITH =)`: btree_gist's class there is text's and doesn't have citext's `=`.
-- PostgreSQL and the builds after refuse it (42809), so a dump of the constraint doesn't load; the table and its rows do. In its place: EXCLUDE USING btree (c WITH =), or gist over (c::text), which tells 'A' from 'a'.
\echo 'Exclusion constraints over citext by GiST or SP-GiST (their dump is refused when it is loaded):'
SELECT format('%I.%I', n.nspname, r.relname) AS "table", k.conname AS constraint, pg_get_constraintdef(k.oid) AS definition
FROM pg_constraint k JOIN pg_class r ON r.oid = k.conrelid JOIN pg_namespace n ON n.oid = r.relnamespace JOIN pg_class i ON i.oid = k.conindid JOIN pg_am m ON m.oid = i.relam
JOIN pg_index x ON x.indexrelid = i.oid
WHERE k.contype = 'x' AND m.amname IN ('gist', 'spgist') AND EXISTS (
  SELECT FROM pg_attribute a JOIN pg_opclass o ON o.oid = (x.indclass::oid[])[a.attnum - 1] LEFT JOIN pg_attribute c ON c.attrelid = k.conrelid AND c.attnum = (x.indkey::int2[])[a.attnum - 1]
  WHERE a.attrelid = i.oid AND a.attnum <= x.indnkeyatts AND c.atttypid IN (SELECT oid FROM pg_type WHERE typname = 'citext') AND o.opcintype <> c.atttypid)
ORDER BY 1, 2;
