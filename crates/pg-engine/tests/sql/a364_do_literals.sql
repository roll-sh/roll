-- A DO block reads its literals for itself, also when its text has been sent before.
CREATE TABLE a364_d (n int GENERATED ALWAYS AS IDENTITY, d date, at timestamptz);
SET DateStyle = 'ISO, MDY';
SET TIME ZONE 'UTC';
DO $$ BEGIN INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); END $$;
DO $$ BEGIN INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); END $$;
SET DateStyle = 'ISO, DMY';
SET TIME ZONE 'Asia/Tokyo';
DO $$ BEGIN INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); END $$;
DO $$ BEGIN INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); END $$;
SET DateStyle = 'ISO, MDY';
SET TIME ZONE 'UTC';
DO $$ BEGIN INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); END $$;
SELECT * FROM a364_d ORDER BY n;
TRUNCATE a364_d;
DO $$ BEGIN INSERT INTO a364_d (at) VALUES ('now'); END $$;
SELECT pg_sleep(.002);
DO $$ BEGIN INSERT INTO a364_d (at) VALUES ('now'); END $$;
SELECT pg_sleep(.002);
DO $$ BEGIN INSERT INTO a364_d (at) VALUES ('now'); END $$;
SELECT count(DISTINCT at) FROM a364_d;
TRUNCATE a364_d;
-- Within one block it is read once.
DO $$ BEGIN FOR i IN 1..3 LOOP INSERT INTO a364_d (d, at) VALUES ('2/1/2026', '2026-06-01 12:00'); SET LOCAL DateStyle = 'ISO, DMY'; SET LOCAL TIME ZONE 'Asia/Tokyo'; END LOOP; END $$;
SELECT d, at FROM a364_d ORDER BY n;
RESET ALL;
DROP TABLE a364_d;
