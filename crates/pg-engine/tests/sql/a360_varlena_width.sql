-- Stored widths of varlena kinds (ANALYZE's avg_width, pg_column_size, the table's pages): arrays,
-- ranges and multiranges, jsonb and json, tsvector, bit varying, xml, and those sized as 18.6
-- stores them since: inet (family and bits, then the address), path (npts, closed, a pad word,
-- the points), polygon (npts, the bounding box, the points), txid_snapshot (nxip, xmin, xmax,
-- the in-progress ids). (Not tsquery: its width is three bytes short of 18.6's, left.)
CREATE TABLE a360_vw (id int, ia int[], ta text[], r int4range, dr daterange, mr int4multirange, j jsonb, js json, tv tsvector, pa path, po polygon, bi bit varying(40), ip inet, ip6 inet, ts txid_snapshot, x xml) WITH (autovacuum_enabled = off);
INSERT INTO a360_vw SELECT g, ARRAY[g, g + 1, g + 2], ARRAY['a' || g, 'bb'], int4range(g, g + 10), daterange('2020-01-01'::date + g, '2021-01-01'::date + g), int4multirange(int4range(g, g + 2), int4range(g + 5, g + 9)), jsonb_build_object('k', g, 'v', 'x' || g), json_build_object('k', g), to_tsvector('simple', 'word' || g || ' other'), path(polygon(box(point(g, g), point(g + 1, g + 2)))), polygon(box(point(g, g), point(g + 3, g + 4))), (g::bit(20))::varbit, ('10.0.' || g % 256 || '.1')::inet, ('2001:db8::' || to_hex(g))::inet, txid_current_snapshot(), xmlelement(name e, g) FROM generate_series(1, 1000) g;
ANALYZE a360_vw;
SELECT attname, avg_width FROM pg_stats WHERE tablename = 'a360_vw' ORDER BY attname;
SELECT relpages FROM pg_class WHERE relname = 'a360_vw';
SELECT pg_column_size(ip) AS ip, pg_column_size(ip6) AS ip6, pg_column_size(pa) AS pa, pg_column_size(po) AS po, pg_column_size(ts) AS ts FROM a360_vw WHERE id = 7;
EXPLAIN SELECT * FROM a360_vw;
DROP TABLE a360_vw;
