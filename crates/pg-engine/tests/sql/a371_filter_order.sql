-- the cheaper condition of a filter is checked first, a cast counted by the functions it runs: with a length two, as text to a number
create table fo(k float8, t text, v varchar(9), d timestamp); insert into fo values (1, '1', '1', '2020-01-01'), (1.1, '1.1', '1.1', null), (16777217, 'x', 'x', null), ('inf', null, null, 'infinity');
select count(*) from fo where k <> 'inf' and k::int = 1.1 and k::numeric(5,1) = 1.1; select count(*) from fo where k <> 'inf' and k::numeric(5,1) = 1.1 and k::int = 1.1;
explain (costs off) select * from fo where k::int = 1.1 and k::numeric(5,1) = 1.1; explain (costs off) select * from fo where k::numeric(5,1) = 1.1 and k::int = 1.1; explain (costs off) select * from fo where k::numeric(5,1) = 1.1 and k::int = 1;
explain (costs off) select * from fo where t::int = 1 and k::int = 1; explain (costs off) select * from fo where t::varchar(3) = 'a' and v = 'a'; explain (costs off) select * from fo where v::varchar(3) = 'a' and v::text = 'a' and t::char(3) = 'a'; explain (costs off) select * from fo where d::timestamp(0) = 'epoch' and d::date = 'epoch' and d::timestamptz(2) = 'epoch' and d::text = 'x';
explain (costs off) select * from fo where k::text = '1' and k::numeric = 1 and k = 1;
drop table fo;
