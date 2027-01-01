-- What a DELETE's trigger returns isn't stored: no domain has a say, only the number of columns and their types.
create domain od_n as int not null; create domain od_p as int check (value > 0); create table od(id int, v od_n, w od_p); insert into od select g, g, g from generate_series(1, 6) g;
create function od_f() returns trigger language plpgsql as $$ declare r record; begin
  case old.id when 1 then select new.* into r; return r; when 2 then return row(new.id, new.v, new.w); when 3 then return old; when 4 then return row(1); when 5 then return row('x'::text, 1, 1); else return null; end case; end $$;
create trigger t before delete on od for each row execute function od_f();
delete from od where id = 1 returning *; delete from od where id = 2 returning *; delete from od where id = 3 returning *; delete from od where id = 4; delete from od where id = 5; delete from od where id = 6;
select id from od order by id;
drop table od; drop function od_f; drop domain od_n, od_p;
