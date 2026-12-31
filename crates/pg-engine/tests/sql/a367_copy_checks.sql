-- COPY into tables with CHECKs: a row that fails, a NULL, and a value the CHECK fails for.
create table y(i int, t text, check (i < 5), check (length(t) < 4 or t <> 'long'));
copy y from stdin;
1\ta
2\tlong
\.
copy y from stdin;
1\ta
\N\tb
3\t\N
4\tccc
\.
copy y from stdin;
1\ta
7\tb
2\tc
\.
copy y from stdin with (format csv);
4,"x y"
,
6,z
\.
create table z(i int, check (10 / i < 6));
copy z from stdin;
5
0
\.
copy z from stdin;
5
\N
1
\.
select *, ctid from y; select count(*) from z;
