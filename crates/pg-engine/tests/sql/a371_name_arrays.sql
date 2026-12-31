-- an array of names has the collation its elements derive, and an array cast to names name's own beside its
create table nc1(k text collate "en-x-icu", i int, n name, ns name[], ts text[], tc text[] collate "de-x-icu"); insert into nc1 values('a',0,'a','{a}','{a}','{a}'),('B',1,'b','{b}','{b}','{b}');
select i from nc1 where k::name = any (array['a'::text::name, 'b'::text::name]::name[]);
select i from nc1 where k::name = any (array['a'::text::name, 'b'::text::name]);
select i from nc1 where k::name = any (array['a'::name, 'b'::text::name]);
select i from nc1 where k::name = 'a'::text::name;
select i from nc1 where k::name < 'a'::text::name;
select i from nc1 where k::name = any (array['a','b']::name[]);
select i from nc1 where k::name = any (array['a'::text,'b']::name[]);
select i from nc1 where k::name = any (ns);
select i from nc1 where k::name = any (ts::name[]);
select i from nc1 where k::name = any (tc::name[]);
select i from nc1 where k = any (ts);
select i from nc1 where k = any (tc);
select i from nc1 where k = any (array['a'::text::name, 'b']::text[]);
select collation for ('a'::text::name), collation for (array['a'::text::name]), collation for (array['a'::text::name]::name[]), collation for (ts::name[]), collation for (tc::name[]), collation for (ns::text[]), collation for (tc::varchar[]), collation for (array['a','b']::name[]), collation for ('{a}'::name[]), collation for (null::name) from nc1 limit 1;
select i from nc1 where k::name > ('a'::text::name)::name; select i from nc1 where k::name > lower('A')::name; select i from nc1 where k::name > (i::text)::name order by 1;
select i from nc1 where k::name > ('a'::text collate "C")::name; select i from nc1 where k::name = (select 'a'::text::name);
drop table nc1;
