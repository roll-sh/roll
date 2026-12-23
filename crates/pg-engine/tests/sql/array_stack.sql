-- Only the new dimension starts at 1. Inner lengths and lower bounds must agree.
SELECT ARRAY['[0:1]={1,2}'::int[], '[0:1]={3,NULL}'::int[]], ARRAY(SELECT '[0:1]={1,2}'::int[]);
SELECT array_agg(a ORDER BY i DESC) FROM (VALUES (1, '[0:1]={1,2}'::int[]), (2, '[0:1]={3,NULL}'::int[])) v(i,a);
SELECT array_agg(a ORDER BY a DESC) FROM (VALUES ('[0:1]={1,2}'::int[]), (ARRAY[3,4])) v(a);
SELECT ARRAY(SELECT a FROM (VALUES ('[0:0][1:2]={{1,2}}'::int[]), ('[0:0][2:3]={{1,2}}'::int[])) v(a));
-- ARRAY[...] permits all-empty subarrays. Accumulation checks each row in input order.
SELECT ARRAY[NULL::int[], '{}'::int[]], ARRAY[NULL::int], ARRAY(SELECT NULL::int);
SELECT ARRAY(SELECT NULL::int[]);
SELECT array_agg(a ORDER BY i) FROM (VALUES (1, ARRAY[1]), (2, '{}'::int[]), (3, NULL::int[])) v(i,a);
SELECT array_agg(CASE WHEN x=0 THEN '{}'::int[] ELSE ARRAY[1/(x-1)] END) FROM generate_series(0,1) x;
SELECT array_agg('{{{{{{1}}}}}}'::int[]);
-- A domain over an array still contributes one scalar per row.
CREATE DOMAIN stack_vector AS int[];
SELECT ARRAY(SELECT NULL::stack_vector), ARRAY(SELECT '[0:1]={1,2}'::stack_vector);
DROP DOMAIN stack_vector;
