-- Everything kept between two runs of a statement has the dates that it read itself: with its own settings, not with those of another
-- statement of the same text; and it keeps them until it is analyzed again.
CREATE TABLE a364_k (n int GENERATED ALWAYS AS IDENTITY, who text, d date, at timestamptz);
CREATE SCHEMA a364_a;
CREATE SCHEMA a364_b;
CREATE FUNCTION a364_a.put(w text) RETURNS void LANGUAGE plpgsql AS $$ BEGIN INSERT INTO public.a364_k (who, d, at) VALUES (w, '2/1/2026', '2026-06-01 12:00'); END $$;
CREATE FUNCTION a364_b.put(w text) RETURNS void LANGUAGE plpgsql AS $$ BEGIN INSERT INTO public.a364_k (who, d, at) VALUES (w, '2/1/2026', '2026-06-01 12:00'); END $$;
CREATE FUNCTION a364_say() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN '2/1/2026'::date - date '2026-01-01'; END $$;
-- Month first, in UTC.
SET DateStyle = 'ISO, MDY';
SET TIME ZONE 'UTC';
PREPARE a364_one(text) AS INSERT INTO a364_k (who, d, at) VALUES ($1, '2/1/2026', '2026-06-01 12:00');
EXECUTE a364_one('prepared, month first');
SELECT a364_a.put('function a, month first');
SELECT a364_say();
DO $$ BEGIN INSERT INTO a364_k (who, d, at) VALUES ('block', '2/1/2026', '2026-06-01 12:00'); END $$;
INSERT INTO a364_k (who, d, at) VALUES ('statement', '2/1/2026', '2026-06-01 12:00');
-- Day first, in Tokyo: the same texts.
SET DateStyle = 'ISO, DMY';
SET TIME ZONE 'Asia/Tokyo';
PREPARE a364_two(text) AS INSERT INTO a364_k (who, d, at) VALUES ($1, '2/1/2026', '2026-06-01 12:00');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
SELECT a364_b.put('function b, day first'), a364_a.put('function a, month first');
SELECT a364_say();
DO $$ BEGIN INSERT INTO a364_k (who, d, at) VALUES ('block', '2/1/2026', '2026-06-01 12:00'); END $$;
INSERT INTO a364_k (who, d, at) VALUES ('statement', '2/1/2026', '2026-06-01 12:00');
-- And back: eight more of each, past the custom plans.
SET DateStyle = 'ISO, MDY';
SET TIME ZONE 'America/New_York';
DO $$ BEGIN FOR i IN 1..8 LOOP PERFORM a364_b.put('function b, day first'), a364_a.put('function a, month first'); END LOOP; END $$;
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
EXECUTE a364_one('prepared, month first');
EXECUTE a364_two('prepared, day first');
DO $$ BEGIN INSERT INTO a364_k (who, d, at) VALUES ('block', '2/1/2026', '2026-06-01 12:00'); END $$;
INSERT INTO a364_k (who, d, at) VALUES ('statement', '2/1/2026', '2026-06-01 12:00');
SELECT who, d, at AT TIME ZONE 'UTC' AS at, count(*) FROM a364_k GROUP BY 1, 2, 3 ORDER BY 1, 2, 3;
-- A trigger's function reads for each table it is fired on.
CREATE TABLE a364_t1 (d date);
CREATE TABLE a364_t2 (d date);
CREATE FUNCTION a364_fire() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.d := '2/1/2026'::date; RETURN NEW; END $$;
CREATE TRIGGER t BEFORE INSERT ON a364_t1 FOR EACH ROW EXECUTE FUNCTION a364_fire();
CREATE TRIGGER t BEFORE INSERT ON a364_t2 FOR EACH ROW EXECUTE FUNCTION a364_fire();
SET DateStyle = 'ISO, MDY';
INSERT INTO a364_t1 VALUES (NULL);
SET DateStyle = 'ISO, DMY';
INSERT INTO a364_t2 VALUES (NULL), (NULL);
INSERT INTO a364_t1 VALUES (NULL), (NULL);
SELECT 't1' AS t, d FROM a364_t1 UNION ALL SELECT 't2', d FROM a364_t2;
DROP TABLE a364_t1, a364_t2;
DROP FUNCTION a364_fire();
-- RESET keeps what was read, DISCARD reads it again.
SET DateStyle = 'ISO, DMY';
RESET ALL;
SELECT a364_say();
SET DateStyle = 'ISO, DMY';
DISCARD PLANS;
SELECT a364_say();
RESET ALL;
DEALLOCATE ALL;
DROP SCHEMA a364_a, a364_b CASCADE;
DROP TABLE a364_k;
DROP FUNCTION a364_say();
