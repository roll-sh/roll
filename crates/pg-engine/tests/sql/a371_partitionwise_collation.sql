-- tables partitioned by keys of different collations aren't joined partition by partition: the same bounds hold other rows
set enable_partitionwise_join = on;
create table pa(k text collate "C", i int) partition by range (k); create table pa1 partition of pa for values from (minvalue) to ('a'); create table pa2 partition of pa for values from ('a') to ('b'); create table pa3 partition of pa for values from ('b') to (maxvalue);
create table pb(k text collate "de-x-icu", i int) partition by range (k); create table pb1 partition of pb for values from (minvalue) to ('a'); create table pb2 partition of pb for values from ('a') to ('b'); create table pb3 partition of pb for values from ('b') to (maxvalue);
create table pc(k text collate "de-x-icu", i int) partition by range (k); create table pc1 partition of pc for values from (minvalue) to ('a'); create table pc2 partition of pc for values from ('a') to ('b'); create table pc3 partition of pc for values from ('b') to (maxvalue);
insert into pa select v, i from unnest(array['A', 'B', 'a', 'b', 'ab', 'Z', 'z', 'ä', '_']) with ordinality q(v, i); insert into pb select * from pa; insert into pc select * from pa;
select count(*) from pa, pb where pa.k = pb.k collate "C"; select count(*) from pa, pb where pa.k = pb.k collate "de-x-icu"; select count(*) from pb, pc where pb.k = pc.k; select count(*) from pb, pc where pb.k = pc.k collate "C";
select count(pb.k), count(*) from pa left join pb on pa.k = pb.k collate "C"; select count(*) from pa full join pb on pa.k = pb.k collate "C"; select count(*) from pa where not exists (select from pb where pa.k = pb.k collate "C");
select count(*) from pa, pb, pc where pa.k = pb.k collate "C" and pb.k = pc.k; select count(*) from pa, lateral (select * from pb where pa.k = pb.k collate "C" limit 1) q;
explain (costs off) select count(*) from pa, pb where pa.k = pb.k collate "C"; explain (costs off) select count(*) from pb, pc where pb.k = pc.k;
drop table pa, pb, pc;
