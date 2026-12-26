-- Recursive descent ignores structural mismatches even in strict mode.
CREATE TABLE docs(i int, j jsonb);
INSERT INTO docs VALUES
  (1,'{"a":{"b":1},"z":[{"b":null},{"c":2}]}'),
  (2,'[{},{"b":2},[{"b":3}],null]'),
  (3,'{"b":4,"c":{"b":5}}'),
  (4,'{"a":0}'), (5,'null');
SELECT i, jsonb_path_query_array(j,'strict $.**.b'), jsonb_path_query_first(j,'strict $.**.b'), j @? 'strict $.**.b' FROM docs ORDER BY i;
SELECT i, jsonb_path_query_array(j,'strict $.**.b','{}',true), jsonb_path_exists(j,'strict $.**.b','{}',true) FROM docs ORDER BY i;
SELECT i, j @@ 'strict exists($.**.b)', j @@ 'strict $.**.b == 3' FROM docs ORDER BY i;
SELECT i, jsonb_path_query_array(j,'strict $.**{1 to 2}.b'), jsonb_path_query_array(j,'strict $.**.a.b') FROM docs ORDER BY i;
SELECT i, jsonb_path_query_array(j,'strict $.**.*.b'), jsonb_path_query_array(j,'strict $.**[*].b') FROM docs ORDER BY i;
SELECT i, jsonb_path_query_array(j,'strict $.**[0 to 4].b'), jsonb_path_query_array(j,'strict $.**.size()') FROM docs ORDER BY i;
SELECT i, jsonb_path_query_array(j,'strict $.** ? (exists(@.b)).b') FROM docs ORDER BY i;
SELECT i, JSON_EXISTS(j,'strict $.**.b' ERROR ON ERROR), JSON_QUERY(j,'strict $.**.b' WITH ARRAY WRAPPER ERROR ON ERROR) FROM docs ORDER BY i;
-- Strict arrays are neither unwrapped on member lookup nor treated as singletons.
SELECT jsonb_path_query_array('[{"b":1}]','strict $.**.b'), jsonb_path_query_array('[{"b":1}]','lax $.**.b');
SELECT jsonb_path_query_array('{"b":1}','strict $.**[0]'), jsonb_path_query_array('{"b":1}','strict $.**[*]');
-- The suppression belongs only to the suffix, and only to structural errors.
SELECT jsonb_path_query_array('{}','strict $.missing.**.b');
SELECT jsonb_path_query_array('{"b":1}','strict $.**.b + $.missing');
SELECT jsonb_path_query_array('{"a":{"b":"bad"}}','strict $.**.b.double()');
SELECT jsonb_path_query_array('{"a":[1,2]}','strict $.**["x"]');
SELECT jsonb_path_query_array('[{"b":1},{"b":"bad"},{"b":2}]','strict $.**.b.double()','{}',true);
DROP TABLE docs;
-- A parenthesized chain still descends. A silenced error at the starting
-- container does not prevent trying that same path on its children.
SELECT jsonb_path_query_array('{"b":1,"d":{"b":[2]}}','strict ($.**.b)[0]');
SELECT jsonb_path_query_array('{"b":"bad","d":{"b":"1"}}','strict $.**.b.double()','{}',true);
SELECT jsonb_path_exists('{"b":"bad","d":{"b":"1"}}','strict $.**.b.double()','{}',true);
SELECT jsonb_path_match('{"b":"bad","d":{"b":"1"}}','strict exists($.**.b.double())');
