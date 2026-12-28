-- a prepared statement whose result is a composite: the same type, whatever columns it has by now; one whose own columns change isn't
create table prw(id int, a int, b text); insert into prw values (1, 5, 'x'); create type prc as (x int, y text); create table pru(c prc); insert into pru values ('(1,a)');
prepare p1 as select row(prw) from prw; prepare p2 as select prw from prw; prepare p3 as select * from prw; prepare p4 as select row(prw.*) from prw; prepare p5 as select array_agg(prw) from prw; prepare p6 as select (select prw) from prw; prepare p7 as select row_to_json(prw) from prw; prepare q1 as select c from pru; prepare q2 as select row(c) from pru;
execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p7; execute q1; execute q2;
alter table prw rename a to a2; execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p7;
alter table prw add c int default 7; execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p7;
create index on prw(id); execute p1; execute p2; execute p5;
alter table prw alter a2 type bigint; execute p1; execute p2; execute p3; execute p4; execute p5; execute p6; execute p7;
alter table prw drop c; execute p1; execute p2; execute p3; execute p5; execute p7;
alter type prc add attribute z int; execute q1; execute q2; alter type prc rename attribute x to w; execute q1; execute q2;
create table prv(m numeric(6,2)); prepare p8 as select m from prv; execute p8; alter table prv alter m type numeric(8,2); execute p8; alter table prv alter m type text; execute p8;
deallocate all; drop table prw, pru, prv; drop type prc;
