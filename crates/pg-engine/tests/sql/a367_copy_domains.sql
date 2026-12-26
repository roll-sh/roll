-- COPY only coerces supplied values and actual defaults to the domain.
CREATE DOMAIN required_int AS int NOT NULL;
CREATE DOMAIN positive_int AS int DEFAULT 7 CHECK (VALUE > 0);
CREATE TABLE dc (id int, a required_int, b positive_int);
COPY dc(id) FROM STDIN;
1
\.
COPY dc(id) FROM STDIN WHERE a IS NULL AND b = 7;
2
\.
COPY dc(id, a) FROM STDIN;
3	\N
\.
COPY dc(id, a) FROM STDIN (DEFAULT 'def');
4	def
\.
INSERT INTO dc(id) VALUES (5);
SELECT * FROM dc ORDER BY id;
ALTER TABLE dc ALTER COLUMN b SET DEFAULT -1;
COPY dc(id) FROM STDIN WHERE false;
6
\.
COPY dc(id, b) FROM STDIN (DEFAULT 'def');
7	def
\.
CREATE TABLE dcpart (id int, a required_int) PARTITION BY LIST(id);
CREATE TABLE dcleaf (a required_int DEFAULT 9, id int);
ALTER TABLE dcpart ATTACH PARTITION dcleaf FOR VALUES IN (1);
COPY dcpart(id) FROM STDIN;
1
\.
SELECT * FROM dcpart;
CREATE DOMAIN price AS numeric(5,2) CHECK (VALUE < 5);
CREATE TABLE dcprice (v price);
COPY dcprice FROM STDIN (FORMAT csv, ON_ERROR ignore, LOG_VERBOSITY verbose);
"4.999"
4.994
\.
SELECT * FROM dcprice;
-- A supplied value runs the domain check once, even through a partition.
CREATE SEQUENCE dcseq;
CREATE DOMAIN counted AS int CHECK (nextval('dcseq') > 0);
CREATE TABLE counted_root (v counted) PARTITION BY RANGE(v);
CREATE TABLE counted_leaf PARTITION OF counted_root DEFAULT;
COPY counted_root FROM STDIN;
1
2
\.
SELECT last_value FROM dcseq;
