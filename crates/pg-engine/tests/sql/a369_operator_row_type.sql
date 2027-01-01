-- An operator with a polymorphic result gives the type of its operands: `NEW #= hstore(..)` is a row of the table, wherever it stands.
create extension hstore; create table ot(id int, v varchar(6)); create table og(k int, id int, v varchar(6)); alter table og drop column k;
create function ot_how(how int, t text, rel text) returns setof text language plpgsql as $$
declare body text; r text; n int := 0; bodies text[] := array['return new #= hstore(''v'', ''hs'');', 'return (new #= hstore(tg_argv[0], ''arg''));', 'return (select new #= hstore(''v'', ''hs''));', 'return (new #= hstore(''v'', ''hs'')) #= hstore(''id'', ''7'');', 'return new #= null::hstore;',
  'return case when new.id > 0 then new #= hstore(''v'', ''hs'') else new end;', 'return coalesce(new #= hstore(''v'', ''hs''), new);', 'return (new #= hstore(''v'', ''hs''))::REL;', 'new := new #= hstore(''v'', ''hs''); return new;', 'r := new #= hstore(''v'', ''hs''); return r;', 'w := new #= hstore(''v'', ''hs''); return w;',
  'new.v := (new #= hstore(''v'', ''f'')).v; return new;', 'if (new #= hstore(''v'', ''q'')) is distinct from new then new.v := ''d''; end if; return new;', 'return jsonb_populate_record(new, ''{"v": "js"}'');', 'return populate_record(new, hstore(''v'', ''pr''));', 'return new #= hstore(''v'', ''much too long'');'];
begin foreach body in array bodies loop n := n + 1;
  execute format('create function ot_f() returns trigger language plpgsql as %L', 'declare r record; w ' || rel || '; begin ' || replace(body, 'REL', rel) || ' end');
  execute format('create trigger t %s on %s for each row execute function ot_f(''v'')', t, rel);
  begin execute format(case when t like '%insert' then 'insert into %s values (1, ''a'') returning %1$s::text' when t like '%update' then 'update %s set id = 3 returning %1$s::text' else 'delete from %s returning %1$s::text' end, rel) into r; return next n || ' ' || coalesce(r, 'NULL');
  exception when others then return next n || ' ' || sqlstate || ' ' || sqlerrm; end;
  execute 'drop function ot_f() cascade'; execute 'truncate ' || rel; execute 'insert into ' || rel || ' values (1, ''z'')';
end loop; end $$;
set client_min_messages = warning;
insert into ot values (1, 'z'); insert into og values (1, 'z');
select ot_how(1, t, rel) from (values ('before insert', 'ot'), ('before update', 'ot'), ('before insert', 'og'), ('before update', 'og')) x(t, rel);
reset client_min_messages;
select pg_typeof(m #= hstore('v', 'x')), (m #= hstore('v', 'x')).v, (m #= hstore('v', 'x')).*, to_jsonb(m #= hstore('v', 'x')) from og m;
create view ov as select m #= hstore('v', 'x') as q from ot m; select (q).v from ov; select pg_get_viewdef('ov'::regclass);
create table oc as select m #= hstore('v', 'x') as q from ot m; select (q).id, pg_typeof(q) from oc;
insert into ot select (m #= hstore('id', '9')).* from ot m returning *;
select row(1, 2) #= hstore('f1', '3'); select null::ot #= hstore('v', 'x');
drop table oc; drop view ov; drop function ot_how; drop table ot, og; drop extension hstore;
