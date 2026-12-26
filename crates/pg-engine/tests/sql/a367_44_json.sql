-- An absent value can skip its key, except for uniqueness and JSONB's NULL key check.
SELECT json_object('a': 1, NULL: NULL, 'b': 2 ABSENT ON NULL RETURNING json);
SELECT json_object(NULL: NULL ABSENT ON NULL WITHOUT UNIQUE KEYS RETURNING text);
SELECT json_object(NULL: NULL ABSENT ON NULL WITH UNIQUE KEYS);
SELECT json_object('a': 1, NULL: NULL ABSENT ON NULL RETURNING jsonb);
SELECT json_object('a': 1, 'a': NULL, NULL: 2 ABSENT ON NULL WITH UNIQUE KEYS RETURNING jsonb);
SELECT json_object('a': 1, 'a': NULL ABSENT ON NULL WITH UNIQUE KEYS RETURNING jsonb);
-- NULL elements matter only along the part of the path visited.
SELECT jsonb_set('{"a":[]}', '{a,NULL}', '1');
SELECT jsonb_insert('[0]', '{NULL}', '1');
SELECT '[0]'::jsonb #- '{NULL}';
SELECT jsonb_set('[]', '{NULL}', '1', false), jsonb_set('{"a":1}', '{missing,NULL}', '1');
SELECT jsonb_set('{}', ARRAY[['a']], '1');
-- JSONB drops converted JSON nulls too, before keeping the last value for each key.
SELECT json_object('a': 1, 'a': 'null'::jsonb ABSENT ON NULL RETURNING jsonb),
       json_object('a': 1, 'a': 'null'::jsonb ABSENT ON NULL RETURNING json);
