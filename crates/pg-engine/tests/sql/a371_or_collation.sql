-- an OR or IN whose arms take their collation from a column of another table: the same rows by an index as by the table
create collation ci(provider=icu,locale='und-u-ks-level2',deterministic=false); create collation de(provider=icu,locale='de');
create table s(id int, t text, v varchar(9)); insert into s values (1,'a','a'),(2,'A','A'),(3,'b','b'),(4,'B','B'),(5,'~','~'),(6,null,null);
create table o(ci text collate ci, d text collate de, c text collate "C", t text); insert into o values ('a','a','a','a');
create index s_t on s(t); create index s_c on s(t collate "C"); create index s_p on s(t text_pattern_ops); create index s_d on s(t collate de); create index s_i on s(t collate ci); create index s_v on s(v); create index s_n on s(id, t);
create function q(cond text) returns table(by_index text, by_table text) language plpgsql as $$ begin
  set local enable_hashjoin = off; set local enable_mergejoin = off; set local enable_seqscan = off; set local enable_indexscan = on; set local enable_bitmapscan = on; set local enable_indexonlyscan = on;
  execute 'select string_agg(s.id::text, '','' order by s.id) from o join s on ' || cond into by_index;
  set local enable_seqscan = on; set local enable_indexscan = off; set local enable_bitmapscan = off; set local enable_indexonlyscan = off;
  execute 'select string_agg(s.id::text, '','' order by s.id) from o join s on ' || cond into by_table; return next; end $$;
select c, q.* from unnest(array['s.t = o.ci', 's.t = o.ci or s.t = ''b''', 's.t = ''b'' or s.t = o.ci', 's.t in (o.ci, ''b'')', 's.t in (''b'', o.ci, ''~'')', 'o.ci = s.t or ''b'' = s.t', 's.t = any (array[o.ci, ''b''])',
  's.v = o.ci or s.v = ''b''', 's.v in (o.ci, ''b'')', '(s.id = 2 or s.id = 3) and (s.t = o.ci or s.t = ''b'')', 's.t = o.d or s.t = ''b''', 's.t in (o.c, ''B'')', 's.t = o.t or s.t = o.ci', 's.t = o.t or s.t = ''b''', 's.t < o.ci or s.t < ''B''',
  's.t collate ci = ''a'' or s.t collate ci = ''B''', 's.t = o.ci collate "C" or s.t = ''b'' collate "C"', 's.t = o.ci collate "C" or s.t = ''b''', 's.t = o.ci or s.t is null']) with ordinality u(c, n), q(c) order by n;
drop function q; drop table s, o; drop collation ci; drop collation de;
