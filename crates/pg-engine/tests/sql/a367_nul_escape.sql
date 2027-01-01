select '"\x00"'::jsonpath;
select '"\x0"'::jsonpath;
select '"\x41"'::jsonpath;
select '"\u0000"'::jsonpath;
select '"\x"'::jsonpath;
select '"a\x4g"'::jsonpath;
select '$."\x4142"'::jsonpath;
