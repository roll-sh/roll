-- A COPY whose transaction fails as it commits says only that: no tag before it.
CREATE TABLE d (i int PRIMARY KEY DEFERRABLE INITIALLY DEFERRED);
COPY d FROM stdin;
1
1
\.
COPY (INSERT INTO d VALUES (2), (2) RETURNING i) TO STDOUT;
SELECT count(*) FROM d;
COPY d FROM stdin;
3
\.
SELECT count(*) FROM d;
DROP TABLE d;
