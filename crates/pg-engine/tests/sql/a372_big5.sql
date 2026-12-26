-- BIG5 to and from EUC_TW and MULE_INTERNAL against 18.6: every code of either side, as hashes (what each
-- answers, or its SQLSTATE), and some as they are.
CREATE FUNCTION a372_c(b bytea, f name, t name) RETURNS text LANGUAGE plpgsql AS $$
BEGIN RETURN encode(convert(b, f, t), 'hex'); EXCEPTION WHEN others THEN RETURN SQLSTATE; END $$;
SELECT h >> 4 AS lead, count(*), md5(string_agg(a372_c(b, 'BIG5', 'EUC_TW'), ',' ORDER BY b)) AS euc_tw, md5(string_agg(a372_c(b, 'BIG5', 'MULE_INTERNAL'), ',' ORDER BY b)) AS mule
  FROM (SELECT h, set_byte(set_byte('\x0000', 0, h), 1, l) b FROM generate_series(128, 255) h, generate_series(0, 255) l) x GROUP BY 1 ORDER BY 1;
SELECT p, count(*), md5(string_agg(a372_c(p || b, 'EUC_TW', 'BIG5'), ',' ORDER BY b)) AS big5
  FROM (VALUES (''::bytea), ('\x8ea1'), ('\x8ea2'), ('\x8ea3'), ('\x8ea4'), ('\x8ea5'), ('\x8ea6'), ('\x8ea7'), ('\x8ea8')) v(p),
       (SELECT set_byte(set_byte('\x0000', 0, h), 1, l) b FROM generate_series(160, 255) h, generate_series(160, 255) l) x GROUP BY 1 ORDER BY 1;
SELECT p, count(*), md5(string_agg(a372_c(p || b, 'MULE_INTERNAL', 'BIG5'), ',' ORDER BY b)) AS big5
  FROM (VALUES ('\x91'::bytea), ('\x95'), ('\x96'), ('\x9df5'), ('\x9df6'), ('\x9df7'), ('\x9df8'), ('\x9dfa'), ('\x9dfb')) v(p),
       (SELECT set_byte(set_byte('\x0000', 0, h), 1, l) b FROM generate_series(126, 255) h, generate_series(126, 255) l) x GROUP BY 1 ORDER BY 1;
SELECT convert('\x61a44062'::bytea, 'BIG5', 'EUC_TW'), convert('\x61c4a162'::bytea, 'EUC_TW', 'BIG5'), convert('\xc940a440'::bytea, 'BIG5', 'MULE_INTERNAL');
SELECT convert('\xf9fe'::bytea, 'BIG5', 'EUC_TW');
SELECT convert('\xffff'::bytea, 'BIG5', 'MULE_INTERNAL');
SELECT convert('\xa4'::bytea, 'BIG5', 'EUC_TW');
SELECT convert('\x8ea7a1a1'::bytea, 'EUC_TW', 'BIG5');
SELECT convert('\x91b0a1'::bytea, 'MULE_INTERNAL', 'BIG5');
DROP FUNCTION a372_c;
