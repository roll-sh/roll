-- an index on an array column isn't searched for a cast that cuts its elements, and a cast to a column's own type is the column
create table ck(k varchar[], n numeric[], b varbit[], i int); insert into ck values ('{ab}', '{1.42}', '{101}', 0), ('{a}', '{1.4}', '{1}', 1), ('{b}', '{2}', '{0}', 2);
create index on ck(k); create index on ck(n); create index on ck(b); create index on ck(i) where k = '{a}'; set enable_seqscan = off;
select i from ck where k::varchar(1)[] = '{a}' order by i;
select i from ck where n::numeric(5,1)[] = '{1.4}' order by i;
select i from ck where b::varbit(1)[] = '{1}' order by i;
select i from ck where k::varchar(1)[] = '{a}' and k = '{ab}';
update ck set i = i where k::varchar(1)[] = '{a}' returning i;
explain (costs off) select i from ck where k::varchar(1)[] = '{a}';
reset enable_seqscan;
create table cs(k varchar, w varchar(5), d int); create unique index cs_k on cs((k::varchar)); create index cs_w on cs((w::varchar)); create index cs_w5 on cs((w::varchar(5)));
select indexrelid::regclass, indkey, pg_get_indexdef(indexrelid) from pg_index where indrelid = 'cs'::regclass order by 1;
insert into cs values ('a', 'x', 1) on conflict (k) do nothing; insert into cs values ('a', 'y', 2) on conflict (k) do update set d = 2 returning d; insert into cs values ('a', 'y', 2) on conflict ((k::varchar)) do nothing;
set enable_seqscan = off; select k from cs where k = 'a'; select w from cs where w = 'x';
drop table ck, cs;
