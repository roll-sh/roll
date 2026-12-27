-- errors name a value's type as it is declared: the domain, not what it is made of
create domain dj as jsonb; create domain di as int; create domain dt as text; create domain da as int[]; create domain dp as point;
create table q (j dj, i di, t dt, a da, p dp, n int);
insert into q values ('1', 1, 'x', '{1}', '(1,1)', 1);
select min(j) from q; select sum(t) over () from q; select nofn(i, t, n, a) from q; select lower(i) from q; select nofn(x => i) from q;
select i || i from q; select j + 1 from q; select -t from q; select i operator(pg_catalog.||) i from q; select nullif(p, p) from q; select p is distinct from p from q;
select date_trunc('day', i) from q; select nofn(array[i]) from q; select a[1]::dt + 1 from q; select nofn('1'::di + 1);
select i::jsonb from q; select p::int from q; select n::point from q;
insert into q (n) values ('1'::dj); insert into q (n) select j from q; update q set i = t; update q set n = j;
select * from q where i; select * from q where t limit 1; select case when i then 1 end from q; select * from q limit i;
select i in (j) from q; select i from q union select j from q; select coalesce(i, a) from q; select greatest(i, j) from q;
select distinct p from q; select p from q order by p; select p from q group by p; select p = p from q; select count(distinct p) from q; select rank() over (partition by p) from q;
create function ff(di) returns int language sql as 'select $1'; select ff(t) from q; select ff(j) from q;
alter table q add nn dj default 5; alter table q alter i type point;
create index on q using gist (t); create index on q using brin (j); create index on q (p); create table z (p dp primary key); create index on q (i collate "C");
select sum(i), max(t), i + 1 from q group by i;
create type cc as (a int); create domain da as int[];
create table de1 (a dj default 5); create table de2 (a int, b dj generated always as (a) stored); create table de (a int); alter table de add b da default 5; alter table de add c di; alter table de alter c set default '1'::jsonb; create domain dk as dj default 5; create table de3 (a di default point(1,1)); create table de4 (a dj[] default 7); create domain dl as varchar(3) default 5; create domain dm as int default point(1,1);
-- an int2vector is an array: indexes and their class
create table iv (k int2vector, n int); insert into iv values ('1 2', 1), ('1 3', 2), ('0', 3), ('1 2', 4); create index iv_k on iv (k); create unique index iv_u on iv (k, n); set enable_seqscan = off; explain (costs off) select k from iv where k = '1 2'; select n from iv where k = '1 2' order by n; select k, n from iv order by k, n; select k, count(*) from iv group by k order by k; select indexrelid::regclass, opcname from pg_index i join pg_opclass o on o.oid = indclass[0] where indrelid = 'iv'::regclass order by 1; create index on iv using hash (k);
