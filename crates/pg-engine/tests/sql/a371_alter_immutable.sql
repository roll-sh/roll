-- ALTER COLUMN TYPE makes an index over an expression, or a partial one, anew: refused where that isn't immutable over the new type
create table a(id int, x timestamp, y timestamp, z timestamp, n int); insert into a values (1, '2020-01-01', '2020-01-02', '2020-01-03', 1);
create index a_x on a ((x + interval '1 day')); alter table a alter x type timestamptz; alter table a alter x type timestamp(0); drop index a_x;
create index a_p on a (id) where x > timestamp '2019-01-01'; alter table a alter x type timestamptz; alter table a alter x type date; drop index a_p;
create index a_d on a ((y - z)); alter table a alter y type timestamptz; alter table a alter y type timestamptz, alter z type timestamptz;
create index a_e on a ((extract(day from x))); alter table a alter x type timestamptz; alter table a alter x type date;
create index a_n on a ((n + 1)) where n > 0; alter table a alter n type bigint; alter table a alter n type numeric;
create index a_t on a ((x::text)); create index a_c on a ((n::text)); alter table a alter n type float8;
select c.relname, indisvalid, pg_get_indexdef(indexrelid) from pg_index join pg_class c on c.oid = indexrelid where indrelid = 'a'::regclass order by 1;
create table p(k int, x timestamp) partition by list (k); create table p1 partition of p default; create index p_x on p ((x + interval '1 day')); alter table p alter x type timestamptz;
create extension btree_gist; create table e(x timestamp, exclude using gist ((x + interval '1 day') with =)); alter table e alter x type timestamptz; drop table a, p, e; drop extension btree_gist;
