-- Concatenation requires the lengths AND lower bounds of the inner dimensions to agree.
SELECT '{{1,2}}'::int[] || '[2:2][0:1]={{3,4}}'::int[];
SELECT '[2:2][0:1]={{3,4}}'::int[] || '{{1,2}}'::int[];
SELECT '[0:1]={1,2}'::int[] || '{{3,4}}'::int[];
SELECT '{{3,4}}'::int[] || '[0:1]={1,2}'::int[];
SELECT '[1:1][0:1]={{1,2}}'::int[] || '[2:2][0:1]={{3,4}}'::int[];
SELECT '[0:1]={1,NULL}'::int[] || '[2:2][0:1]={{3,4}}'::int[];
SELECT '[2:2][0:1]={{3,4}}'::int[] || '[0:1]={1,NULL}'::int[];
SELECT '[0:1]={1,2}'::int[] || '[3:4]={3,4}'::int[];
