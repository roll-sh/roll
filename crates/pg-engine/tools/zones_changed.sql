-- zones_changed.sql: read only. What of this database was computed by the rules of a time zone that releases 2026e and 2026f of the tz database changed:
-- indexes, stored generated columns, partition keys and CHECKs over AT TIME ZONE with such a zone written in them. They keep their old values until they
-- are made again: REINDEX INDEX CONCURRENTLY for an index; for a stored column an ALTER TABLE .. ALTER COLUMN .. SET EXPRESSION with its own expression;
-- rows of a partitioned table deleted and inserted again. (A zone that comes from a column or a setting isn't found.)
-- Havana (Cuba), Winnipeg (Canada/Central) and Rainy River are off by an hour in winter: from 2026-11-01 05:00 UTC to 2027-03-14 05:00 UTC in Havana, from
-- 2026-11-01 07:00 UTC on in every winter in the other two; the rest only for some days of 1925 or 1965.
-- What it doesn't find: a timestamptz in those times that was made from a LOCAL time of such a zone (by a session with that TimeZone, or AT TIME ZONE),
-- whenever it was stored: it is an hour too late. Nothing in the value shows that; one from now() or with an offset of its own is right.
WITH z(re) AS (VALUES ('Havana|Cuba|Winnipeg|Rainy_River|Canada/Central|Dublin|Eire|Araguaina|Bahia|Belem|Boa_Vista|Campo_Grande|Cuiaba|Eirunepe|Fortaleza|Maceio|Manaus|Noronha|Porto_Acre|Porto_Velho|Recife|Rio_Branco|Santarem|Sao_Paulo|Brazil/'))
SELECT 'index' AS what, i.indexrelid::regclass::text AS name, pg_get_indexdef(i.indexrelid) AS definition FROM pg_index i, z WHERE pg_get_indexdef(i.indexrelid) ~* re AND (i.indexprs IS NOT NULL OR i.indpred IS NOT NULL)
UNION ALL SELECT 'stored column', a.attrelid::regclass || '.' || a.attname, pg_get_expr(d.adbin, d.adrelid) FROM pg_attribute a JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum, z WHERE a.attgenerated = 's' AND pg_get_expr(d.adbin, d.adrelid) ~* re
UNION ALL SELECT 'partition key', p.partrelid::regclass::text, pg_get_partkeydef(p.partrelid) FROM pg_partitioned_table p, z WHERE pg_get_partkeydef(p.partrelid) ~* re
UNION ALL SELECT 'check', c.conrelid::regclass || '.' || c.conname, pg_get_constraintdef(c.oid) FROM pg_constraint c, z WHERE c.contype = 'c' AND pg_get_constraintdef(c.oid) ~* re;
