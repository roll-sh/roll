-- Objects that belong to an extension by mistake: run it in each database, as a superuser. It only reads
-- catalogs, and runs no function of yours.
--
-- Before cand/a375-1 what another session committed while CREATE EXTENSION (or ALTER EXTENSION ... UPDATE) ran could be
-- recorded as the extension's. Such an object goes with DROP EXTENSION, a table with its rows; it can't be dropped by
-- itself ("extension .. requires it"); and pg_dump LEAVES IT OUT, a table's rows too, without a word. So:
--   1. Don't drop, or drop and create again, an extension before this script has been run. Don't restore from a dump
--      made since the extension was created without looking for the listed objects in it.
--   2. Run the statements in the last column (each lets one object go; nothing else about it changes).
--   3. Run this again: no rows. Then make a new dump.
--
-- What it lists: members in another schema than their extension; those of a kind that none of the extensions here
-- creates (tables, sequences, materialized views, foreign tables, servers, schemas, collations, conversions, event triggers);
-- and casts, foreign-data wrappers and access methods that use nothing of the extension's.
-- Those of another role than the extension's owner, wherever they are. Before cand/a375-2 the owner of an extension could make
-- another role's object its member (ALTER EXTENSION ... ADD), and drop it with the extension: 18.6 refuses that.
-- One you added yourself (ALTER EXTENSION ... ADD) is listed too: leave it.
--
-- What it can't tell: a function, type, view, operator .. in the schema the extension is in, of the extension's owner or the
-- initial superuser, looks like the extension's own. If you keep some there, compare with a new database, where nobody else is at work:
--     psql -XAt -v all=1 -f extension-members.sql <your database> > here
--     (in a new database: the same CREATE EXTENSIONs, the same VERSION and SCHEMA)
--     psql -XAt -v all=1 -f extension-members.sql <the new database> > new
--     diff here new
-- What only `here` has isn't the extension's: ALTER EXTENSION <extension> DROP <kind> <name>, with the words shown.
SET search_path = pg_catalog;
\if :{?all}
\else
  \set all 0
\endif
WITH members AS (
  SELECT x.oid AS ext, x.extowner, coalesce(o.refobjid, 10) AS owner, quote_ident(x.extname) AS extname, quote_ident(n.nspname) AS home, d.classid, d.objid, i.type AS kind, i.schema,
         CASE WHEN i.type IN ('function', 'procedure', 'aggregate') THEN 'ROUTINE'
              WHEN i.type = 'foreign-data wrapper' THEN 'FOREIGN DATA WRAPPER' ELSE upper(i.type) END || ' ' || i.identity AS object
  FROM pg_extension x JOIN pg_namespace n ON n.oid = x.extnamespace
  JOIN pg_depend d ON d.refclassid = 'pg_extension'::regclass AND d.refobjid = x.oid AND d.deptype = 'e'
  CROSS JOIN LATERAL pg_identify_object(d.classid, d.objid, 0) i
  -- (The initial superuser's has no row there: 10. A trusted extension's own objects are that role's.)
  LEFT JOIN pg_shdepend o ON o.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) AND o.classid = d.classid AND o.objid = d.objid
    AND o.objsubid = 0 AND o.refclassid = 'pg_authid'::regclass AND o.deptype = 'o'
  WHERE d.objid >= 16384
    -- (An array type and a table's row type go with the type and the table: without the table, the type was added by itself.)
    AND NOT (d.classid = 'pg_type'::regclass AND EXISTS (SELECT FROM pg_type t LEFT JOIN pg_class c ON c.oid = t.typrelid
      WHERE t.oid = d.objid AND (EXISTS (SELECT FROM pg_type b WHERE b.typarray = t.oid) OR c.relkind <> 'c' AND EXISTS (
        SELECT FROM pg_depend r WHERE (r.classid, r.objid, r.refclassid, r.refobjid, r.deptype) = ('pg_class'::regclass, c.oid, d.refclassid, d.refobjid, 'e')))))
), uses AS (
  SELECT 'pg_cast'::regclass AS class, oid, 'pg_type'::regclass AS on_class, unnest(ARRAY[castsource, casttarget]) AS used FROM pg_cast
  UNION ALL SELECT 'pg_foreign_data_wrapper'::regclass, oid, 'pg_proc'::regclass, fdwhandler FROM pg_foreign_data_wrapper
  UNION ALL SELECT 'pg_foreign_data_wrapper'::regclass, oid, 'pg_proc'::regclass, fdwvalidator FROM pg_foreign_data_wrapper
  UNION ALL SELECT 'pg_am'::regclass, oid, 'pg_proc'::regclass, amhandler FROM pg_am
)
SELECT extname AS extension, object, format('ALTER EXTENSION %s DROP %s;', extname, object) AS "to let it go"
FROM members m
WHERE :all <> 0 OR schema <> home OR owner NOT IN (extowner, 10)
   OR kind IN ('table', 'sequence', 'materialized view', 'foreign table', 'server', 'schema', 'collation', 'conversion', 'event trigger')
   OR classid = 'pg_type'::regclass AND EXISTS (SELECT FROM pg_type t JOIN pg_class c ON c.oid = t.typrelid WHERE t.oid = objid AND c.relkind <> 'c')
   OR kind IN ('cast', 'foreign-data wrapper', 'access method') AND NOT EXISTS (
     SELECT FROM uses u JOIN members o ON o.ext = m.ext AND o.schema = o.home AND o.classid = u.on_class AND o.objid = u.used WHERE u.class = m.classid AND u.oid = m.objid)
ORDER BY extname COLLATE "C", object COLLATE "C";
RESET search_path;
