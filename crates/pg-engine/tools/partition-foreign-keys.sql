-- Foreign keys of partitioned tables that some partition doesn't have: run it in each database. It only reads catalogs.
-- (The first login in a database after the upgrade names them in the server's log too, once.)
--
-- Before the version of the engine that brought this file, a foreign key given with a new column (ALTER TABLE <partitioned table>
-- ADD COLUMN c .. REFERENCES ..) reached the table and not its partitions. The partitions hold the rows, so nothing checked them: INSERT and UPDATE took values the
-- referenced table doesn't have. (Its DELETE and UPDATE were checked.) A key added by ADD FOREIGN KEY to a column that was
-- there, or written in CREATE TABLE, reached them all. A new build enforces such a key only once it is made again. So:
--   1. Run the query in the column "rows it would refuse". Correct or delete what it finds.
--   2. Run the statement in the last column. It drops the key and adds it again, to the partitions too, in one step: if there are
--      such rows left it fails, names one, and changes nothing. It locks the table and reads all its rows.
--   3. Run this again: no rows.
-- The statement makes the key anew: a COMMENT on it is lost, and one that a partition was given by hand meanwhile becomes the table's.
-- A partition detached since isn't listed, for nothing in the catalogs tells: it is a table without the key, where PostgreSQL's keeps one. Who
-- has detached partitions of such a table should look at those too.
--
-- One line for each key and partition. A foreign table among the partitions can't have a foreign key: a line that says so stays until the
-- partition is detached or the key dropped.
SET search_path = pg_catalog;
WITH keys AS (
  SELECT c.oid, c.conname, c.conrelid, c.confrelid, c.conkey, c.confkey, pg_get_constraintdef(c.oid) AS def
  FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid AND t.relkind = 'p'
  WHERE c.contype = 'f'
    -- (Not the entries a key has for each partition of the table it refers to.)
    AND NOT EXISTS (SELECT FROM pg_constraint u WHERE u.oid = c.conparentid AND u.conrelid = c.conrelid)
), lacking AS (
  SELECT k.*, i.inhrelid, p.relkind
  FROM keys k JOIN pg_inherits i ON i.inhparent = k.conrelid AND NOT i.inhdetachpending JOIN pg_class p ON p.oid = i.inhrelid
  WHERE NOT EXISTS (SELECT FROM pg_constraint h WHERE h.conrelid = i.inhrelid AND h.contype = 'f' AND h.conparentid = k.oid)
)
SELECT l.conrelid::regclass AS "table", l.conname AS key, l.inhrelid::regclass || CASE l.relkind WHEN 'f' THEN ' (a foreign table)' ELSE '' END AS "partition without it",
  (SELECT format('SELECT tableoid::regclass, * FROM %s t WHERE %s AND NOT EXISTS (SELECT FROM %s r WHERE %s);', l.inhrelid::regclass, string_agg(format('t.%I IS NOT NULL', a.attname), ' AND ' ORDER BY n),
     l.confrelid::regclass, string_agg(format('r.%I = t.%I', b.attname, a.attname), ' AND ' ORDER BY n))
   FROM unnest(l.conkey, l.confkey) WITH ORDINALITY x(ck, fk, n) JOIN pg_attribute a ON (a.attrelid, a.attnum) = (l.conrelid, x.ck) JOIN pg_attribute b ON (b.attrelid, b.attnum) = (l.confrelid, x.fk)
  ) AS "rows it would refuse",
  CASE l.relkind WHEN 'f' THEN '-- (none: detach the foreign table, or drop the key)'
    -- (A key that a partitioned partition should have had from its parent comes with the parent's.)
    ELSE format('ALTER TABLE %s DROP CONSTRAINT %I, ADD CONSTRAINT %I %s;', l.conrelid::regclass, l.conname, l.conname, l.def) END AS "to give it to them"
FROM lacking l
ORDER BY l.conrelid::regclass::text COLLATE "C", l.conname COLLATE "C", l.inhrelid::regclass::text COLLATE "C";
RESET search_path;
