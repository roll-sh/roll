-- ALTER COLUMN TYPE .. USING a value that breaks a CHECK on the column, in whatever form of expression the CHECK reads it.
CREATE TYPE ct AS (x int, y int);
CREATE TABLE forms (n int, ty text, e text, good text, bad text);
INSERT INTO forms VALUES
  (1, 'int', 'a>0', '1', '-5'),
  (2, 'int', '(ARRAY[a])[1]>0', '1', '-5'),
  (3, 'int', '(ARRAY[1,1])[abs(a)]>0', '1', '-5'),
  (4, 'int', '(ROW(a,2)).f1>0', '1', '-5'),
  (5, 'int', 'CASE a WHEN 1 THEN true ELSE false END', '1', '-5'),
  (6, 'int', 'CASE WHEN a=1 THEN true ELSE false END', '1', '-5'),
  (7, 'int', 'CASE WHEN b=1 THEN a>0 ELSE false END', '1', '-5'),
  (8, 'int', 'COALESCE(a,0)>0', '1', '-5'),
  (9, 'int', 'GREATEST(a,0)>0', '1', '-5'),
  (10, 'int', 'NULLIF(a,-5) IS NOT NULL', '1', '-5'),
  (11, 'int', 'a IN(1,2)', '1', '-5'),
  (12, 'int', 'a BETWEEN 0 AND 9', '1', '-5'),
  (13, 'int', 'a=ANY(ARRAY[1,2])', '1', '-5'),
  (14, 'int', '1=ANY(ARRAY[a])', '1', '-5'),
  (15, 'int', '(a>0) IS TRUE', '1', '-5'),
  (16, 'int', 'NOT(a<0)', '1', '-5'),
  (17, 'int', 'a IS DISTINCT FROM -5', '1', '-5'),
  (18, 'int', '(a)::text=''1''', '1', '-5'),
  (19, 'int', 'CAST(a AS text)=''1''', '1', '-5'),
  (20, 'int', 'abs(a)=a', '1', '-5'),
  (21, 'int', 'ROW(a,b)=ROW(1,1)', '1', '-5'),
  (22, 'int', '(a,b)>(0,0)', '1', '-5'),
  (23, 'int', 'format(''%s'',VARIADIC ARRAY[a])=''1''', '1', '-5'),
  (24, 'int', 'make_interval(days=>a)>interval ''0''', '1', '-5'),
  (25, 'int', '(jsonb_build_object(''k'',a))->>''k''=''1''', '1', '-5'),
  (26, 'int', '(jsonb_build_object(''k'',a))[''k'']=''1''', '1', '-5'),
  (27, 'int', 'xmlserialize(content xmlelement(name x,a) as text)=''<x>1</x>''', '1', '-5'),
  (28, 'int', 'JSON_OBJECT(''k'':a)::text=''{"k" : 1}''', '1', '-5'),
  (29, 'int', 'JSON_ARRAY(a)::text=''[1]''', '1', '-5'),
  (30, 'int', 'JSON_VALUE(jsonb ''{"k":1}'',''$.k?(@==$v)'' PASSING a AS v) IS NOT NULL', '1', '-5'),
  (31, 'int', 'JSON_EXISTS(jsonb ''[1]'',''$[*]?(@==$v)'' PASSING a AS v)', '1', '-5'),
  (32, 'int', 'JSON_SCALAR(a)::text=''1''', '1', '-5'),
  (33, 'int', '(a::text COLLATE "C")=''1''', '1', '-5'),
  (34, 'int', 'timestamptz ''2020-01-01'' AT TIME ZONE make_interval(hours=>a)>''2020-01-01''', '1', '-5'),
  (35, 'int', 'a::text LIKE ''1%''', '1', '-5'),
  (36, 'int', 'a::text SIMILAR TO ''1''', '1', '-5'),
  (37, 'int', '(SELECT true) IS NULL OR a>0', '1', '-5'),
  (38, 'int[]', 'a[1]>0', '''{1}''', '''{-5}'''),
  (39, 'int[]', 'a[1:1]=ARRAY[1]', '''{1}''', '''{-5}'''),
  (40, 'int[]', 'a[b]>0', '''{1}''', '''{-5}'''),
  (41, 'int[]', '0<ALL(a)', '''{1}''', '''{-5}'''),
  (42, 'int[]', 'cardinality(a)=1 AND a[1]=1', '''{1}''', '''{-5}'''),
  (43, 'int[]', '(a||2)[1]>0', '''{1}''', '''{-5}'''),
  (44, 'ct', '(a).x>0', 'ROW(1,2)::ct', 'ROW(-5,2)::ct'),
  (45, 'ct', '(a).x IS NOT NULL AND ((a).x)>0', 'ROW(1,2)::ct', 'ROW(-5,2)::ct'),
  (46, 'ct', '((a)::text)=''(1,2)''', 'ROW(1,2)::ct', 'ROW(-5,2)::ct'),
  (47, 'jsonb', '(a->''k'')::int>0', '''{"k":1}''', '''{"k":-5}'''),
  (48, 'jsonb', '(a[''k''])::int>0', '''{"k":1}''', '''{"k":-5}'''),
  (49, 'jsonb', 'a@>''{"k":1}''', '''{"k":1}''', '''{"k":-5}'''),
  (50, 'jsonb', 'a IS JSON OBJECT AND (a->>''k'')=''1''', '''{"k":1}''', '''{"k":-5}'''),
  (51, 'ct[]', '(a[1]).x>0', 'ARRAY[ROW(1,2)::ct]', 'ARRAY[ROW(-5,2)::ct]'),
  (52, 'text', 'a=''1''', '''1''', '''-5'''),
  (53, 'text', 'substring(a from 1 for 1)=''1''', '''1''', '''-5'''),
  (54, 'text', 'position(''1'' in a)=1', '''1''', '''-5'''),
  (55, 'text', 'trim(a)=''1''', '''1''', '''-5'''),
  (56, 'text', 'overlay(a placing ''x'' from 1)=''x'' AND a<>''-5''', '''1''', '''-5'''),
  (57, 'text', 'a IS JSON AND a=''1''', '''1''', '''-5'''),
  (58, 'text', '(a COLLATE "C")=''1''', '''1''', '''-5'''),
  (59, 'text', 'extract(year from date ''2020-01-01'')>0 AND a>''0''', '''1''', '''-5''');
CREATE FUNCTION form(ty text, e text, good text, bad text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('CREATE TABLE f1 (a %s, b int)', ty);
  EXECUTE format('ALTER TABLE f1 ADD CONSTRAINT w CHECK (%s)', e);
  EXECUTE format('INSERT INTO f1 VALUES (%s, 1)', good);
  BEGIN
    EXECUTE format('ALTER TABLE f1 ALTER a TYPE %s USING %s', ty, bad);
    DROP TABLE f1;
    RETURN 'went through';
  EXCEPTION WHEN check_violation THEN
    DROP TABLE f1;
    RETURN 'refused';
  END;
EXCEPTION WHEN OTHERS THEN
  RETURN SQLSTATE;
END $$;
SELECT n, ty, e, form(ty, e, good, bad) FROM forms ORDER BY n;
DROP FUNCTION form;
DROP TABLE forms;
-- A generated column that reads the column in one of these forms keeps its type.
CREATE TABLE fg (a int[], g bool GENERATED ALWAYS AS (a[1] > 0) STORED, c text, h bool GENERATED ALWAYS AS (c COLLATE "C" > 'a') STORED, d ct, i int GENERATED ALWAYS AS ((d).x) STORED);
ALTER TABLE fg ALTER a TYPE bigint[];
ALTER TABLE fg ALTER c TYPE varchar;
ALTER TABLE fg ALTER d TYPE text USING 'x';
CREATE INDEX fgi ON fg ((a[1]));
CREATE STATISTICS fgs ON (a[1]), c FROM fg;
ALTER TABLE fg DROP COLUMN a;
ALTER TABLE fg DROP COLUMN a CASCADE;
SELECT relname FROM pg_class WHERE relname = 'fgi';
DROP TABLE fg;
DROP TYPE ct;
