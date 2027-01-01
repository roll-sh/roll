-- A row variable takes a value that is of its field's type already as it is: a domain's NULL from a LEFT JOIN isn't asked about. Any other is converted, and checked.
create domain jr_n as text not null; create domain jr_c as int check (value is not null and value > 0); create domain jr_m as jr_n; create type jr_t as (id int, v jr_n, w jr_c);
create table jr(id int, v jr_n, w jr_c); create table jr_p(id int, v text, w int); create table jr_l(id int, x int, v jr_n, w jr_c); alter table jr_l drop column x; insert into jr values (1, 'a', 1); insert into jr_p values (1, 'a', 1), (2, null, null); insert into jr_l values (1, 'l', 2);
do $$ declare v jr; begin select d.* into v from (select 1) o left join jr d on d.id = 99; raise notice '%', v; v := row(5, 'e', 5); raise notice '%', v; end $$;
do $$ declare v jr%rowtype; begin for v in select d.* from (values (1), (99)) o(i) left join jr d on d.id = o.i order by i loop raise notice '%', v; end loop; end $$;
do $$ declare v jr_l%rowtype; begin select d.* into v from (select 1) o left join jr_l d on d.id = 99; raise notice '%', v; execute 'select d.* from (select 1) o left join jr_l d on d.id = 99' into v; raise notice '%', v; end $$;
do $$ declare v jr_t; begin select d.* into v from (select 1) o left join jr d on d.id = 99; raise notice '%', v; end $$;
do $$ declare c cursor for select d.* from (values (1), (99)) o(i) left join jr d on d.id = o.i order by i; v jr; begin open c; fetch c into v; raise notice '%', v; fetch c into v; raise notice '%', v; fetch c into v; raise notice '% %', v, found; end $$;
do $$ declare v jr; begin select * into v from jr_p where id = 1; raise notice '%', v; select * into v from jr_p where id = 2; raise notice '%', v; end $$;
do $$ declare v jr; begin select 3, null::jr_m, 1 into v; raise notice '%', v; end $$;
do $$ declare v jr; begin select 3, 'x', -1 into v; raise notice '%', v; end $$;
do $$ declare v jr; begin select 3 into v; raise notice '%', v; end $$;
do $$ declare v jr; begin select d.id, d.v, 7 into v from (select 1) o left join jr d on d.id = 99; raise notice '%', v; select d.id, d.v, null::int into v from (select 1) o left join jr d on d.id = 99; raise notice '%', v; end $$;
-- A domain over the composite keeps its own say.
create domain jr_d as jr_t check ((value).id is distinct from 2);
do $$ declare v jr_d; begin select 1, 'b'::jr_n, 1::jr_c into v; raise notice '%', v; select 2, 'b'::jr_n, 1::jr_c into v; raise notice '%', v; end $$;
do $$ declare v jr_d; begin select 2, 'b', 1 into v; raise notice '%', v; end $$;
drop domain jr_d;
drop table jr, jr_p, jr_l; drop type jr_t; drop domain jr_m, jr_n, jr_c;
