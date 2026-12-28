-- a prepared statement's result row has its columns' collations: a changed one is another row
create table rc(a int, b text, n name, v varchar(9)); insert into rc values (1, 'x', 'n', 'v'); create type rcc as (x int, y text); create table rch(c rcc); insert into rch values (row(1, 'q'));
prepare p1 as select * from rc; prepare p2 as select b from rc; prepare p3 as select b || 'z' from rc; prepare p4 as select b = 'x' from rc; prepare p5 as select max(b) from rc; prepare p6 as select array[b] from rc; prepare p7 as select b collate "C" from rc; prepare p8 as select n::text from rc; prepare p9 as select case when a = 1 then b end from rc;
prepare p10 as select a from rc; prepare p11 as select rc from rc; prepare p13 as insert into rc(a, b) values (2, 'y') returning b; prepare p14 as select b from rc union all select 'k'; prepare p15 as select (select b from rc limit 1); prepare p17 as select v from rc; prepare p18 as select (c).y from rch; prepare p19 as select b || v from rc; prepare p20 as values ((select b from rc limit 1));
execute p1; execute p2; execute p3; execute p4; execute p13;
alter table rc alter b type text collate "C";
execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p7; execute p8; execute p9; execute p10; execute p11; execute p13; execute p14; execute p15; execute p17; execute p18; execute p19; execute p20;
alter table rc alter b type text collate "default";
execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p9; execute p13; execute p14; execute p15; execute p19; execute p20;
deallocate all; drop table rc, rch; drop type rcc;
