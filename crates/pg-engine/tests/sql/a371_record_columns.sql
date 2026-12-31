-- a column declared as record takes any row without a named type, in RETURN NEXT, RETURN and an array
create function rn1() returns setof record language plpgsql as 'declare r record; begin for r in select 1 a, row(1, 2) b loop return next r; end loop; end'; select * from rn1() as t(a int, b record);
create function rn2() returns setof record language plpgsql as 'declare r record; begin for r in select g a, t b from generate_series(1, 2) g, (values (1, 2)) t loop return next r; end loop; end'; select * from rn2() as t(a int, b record);
create function rn3() returns setof record language plpgsql as 'declare r record; begin select 1 a, row(1, 2) b into r; return next r; r := row(2, null::record); return next r; end'; select * from rn3() as t(a int, b record);
create function rn4() returns setof record language plpgsql as 'begin return query select 1 a, row(1, 2) b; end'; select * from rn4() as t(a int, b record);
create function rn5() returns record language plpgsql as 'declare r record; begin select 1 a, row(1, 2) b into r; return r; end'; select * from rn5() as t(a int, b record);
create type rnt as (x int, y int); create function rn6() returns setof record language plpgsql as 'declare r record; begin select 1 a, row(1, 2)::rnt b into r; return next r; end'; select * from rn6() as t(a int, b record); select * from rn6() as t(a int, b rnt);
create function rn7() returns setof record language plpgsql as 'declare r record; begin select 1 a, array[row(1, 2), row(3, 4)] b into r; return next r; end'; select * from rn7() as t(a int, b record[]); select * from rn1() as t(a int, b rnt); select * from rn1() as t(a int, b text);
drop function rn1, rn2, rn3, rn4, rn5, rn6, rn7; drop type rnt;
