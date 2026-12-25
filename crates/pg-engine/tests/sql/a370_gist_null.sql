-- a null test alone through a GiST index: of a key that isn't a point it returned every row for
-- IS NULL and none for IS NOT NULL
create table t (id int, r int4range, v tsvector, p point);
insert into t select i, case when i % 3 > 0 then int4range(i, i + 3) end, case when i % 4 > 0 then to_tsvector('simple', 'w' || i) end,
  case when i % 5 > 0 then point(i, i) end from generate_series(1, 60) i;
create index tr on t using gist (r);
create index tv on t using gist (v);
create index tp on t using gist (p);
analyze t;
set enable_seqscan = off; set enable_bitmapscan = off;
explain (costs off) select id from t where r is null;
select count(*), sum(id) from t where r is null;
select count(*), sum(id) from t where r is not null;
select count(*), sum(id) from t where r is null and id < 10;
select count(*), sum(id) from t where v is null;
select count(*), sum(id) from t where v is not null;
select count(*), sum(id) from t where p is null;
select count(*), sum(id) from t where p is not null;
select count(*), sum(id) from t where r is not null and r && '[1,9)';
set enable_bitmapscan = on; set enable_indexscan = off;
select count(*), sum(id) from t where r is null;
select count(*), sum(id) from t where r is not null;
