-- a void SQL function whose query has a set-returning function in its select list runs it for every row, and one with an empty body returns nothing
create table vl(n serial, v text); create function vnote(text) returns int language plpgsql as $$begin insert into vl(v) values ($1); return 1; end$$; create function vset(text) returns setof int language plpgsql as $$begin insert into vl(v) values ($1); return next 1; return next 2; end$$;
create function va(int) returns void language sql as $$select vnote('a' || generate_series(1, $1))$$; create function vb(int) returns void language sql as $$select generate_series(1, $1), vnote('b')$$; create function vc(int) returns void language sql as $$select vnote('c' || (vset('s') + $1))$$;
create function vd(int) returns setof void language sql as $$select vnote('d' || unnest(array[1, $1]))$$; create function ve(int) returns void language sql as $$select vnote('e' || 10 / (2 - generate_series(1, $1)))$$; create function vf(int) returns void language sql as $$select vnote('f' || $1)$$;
select va(3); select vb(2) is null; select vc(1); select vd(5); select * from va(2); select * from vd(6); select vf(x) from generate_series(1, 2) x; select v from vl order by n;
truncate vl; select ve(3); select v from vl;
select count(va(x)) from generate_series(1, 2) x; select v, count(*) from vl group by v order by v;
create function v0(int) returns void language sql as ''; create function v1(int) returns setof void language sql as ' -- nothing'; create function v2(int) returns void language sql as ' ; ';
select v0(1), v0(1) is null; select * from v0(1); select v1(1); select * from v1(1); select v2(1); select count(v0(x)) from generate_series(1, 3) x; select x, v1(x) from generate_series(1, 2) x;
create view vv as select v0(1) is null as a, va(1) is null as b; truncate vl; select * from vv; select v from vl;
drop view vv; drop function va, vb, vc, vd, ve, vf, v0, v1, v2, vnote, vset; drop table vl;
