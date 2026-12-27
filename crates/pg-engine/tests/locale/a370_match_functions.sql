-- matching functions called by name, and the greater of two equal strings, under the call's collation
CREATE DATABASE locale_match LOCALE_PROVIDER icu ICU_LOCALE 'en-US' TEMPLATE template0;
\c locale_match
CREATE COLLATION ci (PROVIDER = icu, LOCALE = 'und-u-ks-level2', DETERMINISTIC = false);
SELECT texticlike('É', 'é'), texticlike('É' COLLATE "C", 'é'), texticnlike('É' COLLATE "C", 'é'), texticregexeq('É' COLLATE "C", 'é'), texticregexne('É' COLLATE "C", 'é'), bpchariclike('É' COLLATE "C", 'é'), bpcharicregexeq('É' COLLATE "C", 'é'), nameiclike('É' COLLATE "C", 'é'), nameicregexeq('É' COLLATE "C", 'é'), 'É' COLLATE "C" ~~* 'é', notlike('a', 'A');
SELECT textlike('a' COLLATE ci, 'A'), notlike('a' COLLATE ci, 'A'); SELECT textnlike('a' COLLATE ci, 'A'), notlike('a'::text COLLATE ci, 'A'::text);
SELECT text_larger('a' COLLATE ci, 'A'), text_smaller('a' COLLATE ci, 'A'), bpchar_larger('a' COLLATE ci, 'A'), bpchar_smaller('a' COLLATE ci, 'A'), hashbpchar('a' COLLATE ci) = hashbpchar('A' COLLATE ci);
CREATE TABLE v (i int, x text COLLATE ci, b char(3) COLLATE ci); INSERT INTO v VALUES (1, 'a', 'a'), (2, 'A', 'A'), (3, 'B', 'B'), (4, 'b', 'b'); SELECT max(x), min(x), max(b), min(b) FROM v; SELECT i, max(x) OVER (ORDER BY i), min(x) OVER (ORDER BY i) FROM v ORDER BY i;
\c postgres
DROP DATABASE locale_match;
