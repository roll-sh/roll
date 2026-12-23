-- DISTINCT ON must compare the projected key under the collation used to sort it.
CREATE COLLATION ci34 (provider = icu, locale = 'en-US-u-ks-level1', deterministic = false);
CREATE TABLE letters(i int, g int, s text, t text COLLATE ci34);
INSERT INTO letters(i,g,s) VALUES
 (1,1,'a'),(2,1,'A'),(3,2,'á'),(4,1,'Z'),(5,2,'z'),
 (6,2,'ß'),(7,2,'SS'),(8,1,'é'),(9,1,'É'),(10,1,NULL),(11,1,NULL);
UPDATE letters SET t=s;
SELECT DISTINCT ON (s COLLATE ci34) i,s FROM letters ORDER BY s COLLATE ci34,i DESC;
SELECT DISTINCT ON (s COLLATE ci34) i FROM letters ORDER BY s COLLATE ci34 DESC NULLS LAST,i LIMIT 3 OFFSET 1;
SELECT DISTINCT ON (s COLLATE ci34,g) i,s FROM letters ORDER BY g,s COLLATE ci34 DESC,i;
SELECT DISTINCT ON (v) s COLLATE ci34 AS v,i FROM letters ORDER BY v,i;
SELECT DISTINCT ON (lower(s COLLATE ci34)) i FROM letters ORDER BY lower(s COLLATE ci34),i;
SELECT DISTINCT ON (t) i,s FROM letters ORDER BY t,i;
SELECT DISTINCT ON (t COLLATE "C") i FROM letters ORDER BY t COLLATE "C",i;
-- An omitted ordering key still has to put equivalent values together.
SELECT count(*) FROM (SELECT DISTINCT ON (s COLLATE ci34) i FROM letters) d;
SELECT count(*) FROM (SELECT DISTINCT ON (s COLLATE ci34,g) i FROM letters ORDER BY g) d;
SELECT count(*) FROM (SELECT DISTINCT ON (g,s COLLATE ci34) i FROM letters ORDER BY g) d;
SELECT count(*) FROM (SELECT DISTINCT ON (t) i FROM letters) d;
DROP TABLE letters;
DROP COLLATION ci34;
