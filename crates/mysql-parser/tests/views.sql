SELECT 1 FROM t
--;
SELECT -1 FROM t
--;
SELECT +1 FROM t
--;
SELECT - 1 FROM t
--;
SELECT a FROM t
--;
SELECT A FROM t
--;
SELECT t.a FROM t
--;
SELECT t.A FROM t
--;
SELECT ask.t.a FROM t
--;
SELECT `a` FROM t
--;
SELECT (a) FROM t
--;
SELECT ( a ) FROM t
--;
SELECT a+1 FROM t
--;
SELECT a + 1 FROM t
--;
SELECT a  +  1 FROM t
--;
SELECT a+/* c */1 FROM t
--;
SELECT a+/*!80000 1*/ FROM t
--;
SELECT a /*!80000 +2 */ FROM t
--;
SELECT 'abc' FROM t
--;
SELECT '  abc' FROM t
--;
SELECT "abc" FROM t
--;
SELECT 'abc' 'def' FROM t
--;
SELECT 'a\'b' FROM t
--;
SELECT '' FROM t
--;
SELECT 'a\nb' FROM t
--;
SELECT N'abc' FROM t
--;
SELECT n'abc' FROM t
--;
SELECT _utf8mb4'abc' FROM t
--;
SELECT _latin1'abc' collate latin1_bin FROM t
--;
SELECT _binary'abc' FROM t
--;
SELECT _utf8mb4 x'4142' FROM t
--;
SELECT x'4142' FROM t
--;
SELECT 0x4142 FROM t
--;
SELECT b'101' FROM t
--;
SELECT 0b101 FROM t
--;
SELECT _binary b'101' FROM t
--;
SELECT 1.5 FROM t
--;
SELECT .5 FROM t
--;
SELECT 1. FROM t
--;
SELECT 1e3 FROM t
--;
SELECT 1E3 FROM t
--;
SELECT 1.50 FROM t
--;
SELECT 01 FROM t
--;
SELECT 99999999999999999999 FROM t
--;
SELECT -99999999999999999999 FROM t
--;
SELECT null FROM t
--;
SELECT NULL FROM t
--;
SELECT true FROM t
--;
SELECT TRUE FROM t
--;
SELECT false FROM t
--;
SELECT not a FROM t
--;
SELECT not (a) FROM t
--;
SELECT !a FROM t
--;
SELECT not a = b FROM t
--;
SELECT !a = b FROM t
--;
SELECT a and b FROM t
--;
SELECT a && b FROM t
--;
SELECT a or b or 1 FROM t
--;
SELECT a || b FROM t
--;
SELECT a xor b FROM t
--;
SELECT (a and b) and 1 FROM t
--;
SELECT a and (b or 1) FROM t
--;
SELECT a = b FROM t
--;
SELECT a <=> b FROM t
--;
SELECT a <> b FROM t
--;
SELECT a != b FROM t
--;
SELECT a < b FROM t
--;
SELECT a >= b FROM t
--;
SELECT a | b FROM t
--;
SELECT a & b FROM t
--;
SELECT a ^ b FROM t
--;
SELECT a << 1 FROM t
--;
SELECT a >> 1 FROM t
--;
SELECT a - b FROM t
--;
SELECT a * b FROM t
--;
SELECT a / b FROM t
--;
SELECT a div b FROM t
--;
SELECT a % b FROM t
--;
SELECT a mod b FROM t
--;
SELECT mod(a,b) FROM t
--;
SELECT -a FROM t
--;
SELECT - a FROM t
--;
SELECT -(-a) FROM t
--;
SELECT - -1 FROM t
--;
SELECT -(1) FROM t
--;
SELECT ~a FROM t
--;
SELECT ~ a FROM t
--;
SELECT a is null FROM t
--;
SELECT a is not null FROM t
--;
SELECT isnull(a) FROM t
--;
SELECT a is true FROM t
--;
SELECT a is not true FROM t
--;
SELECT a is false FROM t
--;
SELECT a is unknown FROM t
--;
SELECT a is not unknown FROM t
--;
SELECT a between 1 and 2 FROM t
--;
SELECT a not between 1 and 2 FROM t
--;
SELECT a in (1,2) FROM t
--;
SELECT a in (1) FROM t
--;
SELECT a not in (1,2) FROM t
--;
SELECT a not in (1) FROM t
--;
SELECT a in (select id from t) FROM t
--;
SELECT a not in (select id from t) FROM t
--;
SELECT a = any (select id from t) FROM t
--;
SELECT a <> all (select id from t) FROM t
--;
SELECT a > some (select id from t) FROM t
--;
SELECT (a,b) in ((1,2),(3,4)) FROM t
--;
SELECT (a,b) = (1,2) FROM t
--;
SELECT row(a,b) = row(1,2) FROM t
--;
SELECT (select 1) FROM t
--;
SELECT (select a from t limit 1) FROM t
--;
SELECT ( select 1 ) FROM t
--;
SELECT exists (select 1) FROM t
--;
SELECT not exists (select 1) FROM t
--;
SELECT exists(select * from t) FROM t
--;
SELECT c like 'x%' FROM t
--;
SELECT c not like 'x%' FROM t
--;
SELECT c like 'x%' escape '|' FROM t
--;
SELECT c like 'x%' escape '' FROM t
--;
SELECT c rlike 'x' FROM t
--;
SELECT c regexp 'x' FROM t
--;
SELECT c not regexp 'x' FROM t
--;
SELECT regexp_like(c,'x') FROM t
--;
SELECT c sounds like 'x' FROM t
--;
SELECT 1 member of (j) FROM t
--;
SELECT 1 member of ('[1]') FROM t
--;
SELECT case a when 1 then 2 end FROM t
--;
SELECT case when a then 2 else 3 end FROM t
--;
SELECT if(a,1,2) FROM t
--;
SELECT ifnull(a,1) FROM t
--;
SELECT nullif(a,1) FROM t
--;
SELECT coalesce(a,1) FROM t
--;
SELECT cast(a as char) FROM t
--;
SELECT cast(a as char(10)) FROM t
--;
SELECT cast(a as char(10) charset utf8mb4) FROM t
--;
SELECT cast(a as char charset latin1) FROM t
--;
SELECT cast(a as char character set binary) FROM t
--;
SELECT cast(a as char ascii) FROM t
--;
SELECT cast(a as char unicode) FROM t
--;
SELECT cast(a as char binary) FROM t
--;
SELECT cast(a as nchar) FROM t
--;
SELECT cast(a as nchar(10)) FROM t
--;
SELECT cast(a as binary) FROM t
--;
SELECT cast(a as binary(10)) FROM t
--;
SELECT cast(a as signed) FROM t
--;
SELECT cast(a as signed integer) FROM t
--;
SELECT cast(a as signed int) FROM t
--;
SELECT cast(a as unsigned) FROM t
--;
SELECT cast(a as unsigned integer) FROM t
--;
SELECT cast(a as decimal) FROM t
--;
SELECT cast(a as decimal(10)) FROM t
--;
SELECT cast(a as decimal(10,2)) FROM t
--;
SELECT cast(a as date) FROM t
--;
SELECT cast(a as datetime) FROM t
--;
SELECT cast(a as datetime(3)) FROM t
--;
SELECT cast(a as time) FROM t
--;
SELECT cast(a as time(3)) FROM t
--;
SELECT cast(a as year) FROM t
--;
SELECT cast(a as float) FROM t
--;
SELECT cast(a as float(10)) FROM t
--;
SELECT cast(a as float(30)) FROM t
--;
SELECT cast(a as double) FROM t
--;
SELECT cast(a as real) FROM t
--;
SELECT cast(a as json) FROM t
--;
SELECT cast(point(1,2) as point) FROM t
--;
SELECT cast('2020-01-01 00:00:00' at time zone '+00:00' as datetime) FROM t
--;
SELECT cast('2020-01-01 00:00:00+00:00' at time zone 'UTC' as datetime(2)) FROM t
--;
SELECT convert(a, char) FROM t
--;
SELECT convert(a, char(10)) FROM t
--;
SELECT convert(a, signed) FROM t
--;
SELECT convert(a, json) FROM t
--;
SELECT convert(c using utf8mb4) FROM t
--;
SELECT convert(c using latin1) FROM t
--;
SELECT convert(c using binary) FROM t
--;
SELECT binary c FROM t
--;
SELECT binary 'a' FROM t
--;
SELECT c collate utf8mb4_bin FROM t
--;
SELECT c collate 'utf8mb4_bin' FROM t
--;
SELECT d + interval 1 day FROM t
--;
SELECT interval 1 day + d FROM t
--;
SELECT d - interval 1 day FROM t
--;
SELECT d - interval '1:1' hour_minute FROM t
--;
SELECT date_add(d, interval 1 day) FROM t
--;
SELECT date_sub(d, interval a month) FROM t
--;
SELECT adddate(d, 5) FROM t
--;
SELECT adddate(d, interval 5 day) FROM t
--;
SELECT subdate(d, 5) FROM t
--;
SELECT subdate(d, interval 5 day) FROM t
--;
SELECT addtime(d,'1') FROM t
--;
SELECT timestampadd(day,1,d) FROM t
--;
SELECT timestampadd(sql_tsi_day,1,d) FROM t
--;
SELECT timestampadd(microsecond,1,d) FROM t
--;
SELECT timestampdiff(month,d,now()) FROM t
--;
SELECT extract(year from d) FROM t
--;
SELECT extract(day_hour from d) FROM t
--;
SELECT get_format(date,'EUR') FROM t
--;
SELECT get_format(datetime,'EUR') FROM t
--;
SELECT get_format(timestamp,'EUR') FROM t
--;
SELECT trim(c) FROM t
--;
SELECT trim('a' from c) FROM t
--;
SELECT trim(both 'a' from c) FROM t
--;
SELECT trim(leading 'a' from c) FROM t
--;
SELECT trim(trailing 'a' from c) FROM t
--;
SELECT trim(both from c) FROM t
--;
SELECT trim(leading from c) FROM t
--;
SELECT char(77) FROM t
--;
SELECT char(77,121 using utf8mb4) FROM t
--;
SELECT char(77 using latin1) FROM t
--;
SELECT weight_string(c) FROM t
--;
SELECT weight_string(c as char(2)) FROM t
--;
SELECT weight_string(c as binary(2)) FROM t
--;
SELECT match (c) against ('x') FROM t
--;
SELECT match c against ('x') FROM t
--;
SELECT match (c) against ('x' in natural language mode) FROM t
--;
SELECT match (c) against ('x' in boolean mode) FROM t
--;
SELECT match (c) against ('x' with query expansion) FROM t
--;
SELECT match (c) against ('x' in natural language mode with query expansion) FROM t
--;
SELECT json_value(j,'$.a') FROM t
--;
SELECT json_value(j,'$.a' returning signed) FROM t
--;
SELECT json_value(j,'$.a' returning char(20) null on empty error on error) FROM t
--;
SELECT json_value(j,'$.a' returning unsigned default 1 on empty default 2 on error) FROM t
--;
SELECT j->'$.a' FROM t
--;
SELECT j->>'$.a' FROM t
--;
SELECT t.j->'$.a' FROM t
--;
SELECT default(a) FROM t
--;
SELECT @a FROM t
--;
SELECT @A FROM t
--;
SELECT @`a b` FROM t
--;
SELECT @'a' FROM t
--;
SELECT @a := 1 FROM t
--;
SELECT @a:=1 FROM t
--;
SELECT @@version FROM t
--;
SELECT @@global.sql_mode FROM t
--;
SELECT @@session.sql_mode FROM t
--;
SELECT @@local.sql_mode FROM t
--;
SELECT @@sql_mode FROM t
--;
SELECT now() FROM t
--;
SELECT now(3) FROM t
--;
SELECT now () FROM t
--;
SELECT NOW() FROM t
--;
SELECT current_timestamp FROM t
--;
SELECT current_timestamp() FROM t
--;
SELECT current_timestamp(3) FROM t
--;
SELECT localtime FROM t
--;
SELECT localtimestamp FROM t
--;
SELECT localtime(2) FROM t
--;
SELECT sysdate() FROM t
--;
SELECT sysdate(2) FROM t
--;
SELECT curdate() FROM t
--;
SELECT current_date FROM t
--;
SELECT current_date() FROM t
--;
SELECT curtime() FROM t
--;
SELECT curtime(2) FROM t
--;
SELECT current_time FROM t
--;
SELECT current_time(1) FROM t
--;
SELECT utc_date FROM t
--;
SELECT utc_date() FROM t
--;
SELECT utc_time FROM t
--;
SELECT utc_time(2) FROM t
--;
SELECT utc_timestamp FROM t
--;
SELECT utc_timestamp() FROM t
--;
SELECT utc_timestamp(3) FROM t
--;
SELECT current_user FROM t
--;
SELECT current_user() FROM t
--;
SELECT user() FROM t
--;
SELECT session_user() FROM t
--;
SELECT system_user() FROM t
--;
SELECT database() FROM t
--;
SELECT schema() FROM t
--;
SELECT version() FROM t
--;
SELECT connection_id() FROM t
--;
SELECT last_insert_id() FROM t
--;
SELECT last_insert_id(5) FROM t
--;
SELECT row_count() FROM t
--;
SELECT found_rows() FROM t
--;
SELECT position('a' in c) FROM t
--;
SELECT locate('a',c) FROM t
--;
SELECT locate('a',c,2) FROM t
--;
SELECT instr(c,'a') FROM t
--;
SELECT substring(c,1) FROM t
--;
SELECT substring(c,1,2) FROM t
--;
SELECT substring(c from 1) FROM t
--;
SELECT substring(c from 1 for 2) FROM t
--;
SELECT substr(c,1) FROM t
--;
SELECT substr(c from 1 for 2) FROM t
--;
SELECT mid(c,1,2) FROM t
--;
SELECT mid(c from 1 for 2) FROM t
--;
SELECT left(c,1) FROM t
--;
SELECT right(c,1) FROM t
--;
SELECT repeat(c,1) FROM t
--;
SELECT replace(c,'a','b') FROM t
--;
SELECT insert(c,1,2,'x') FROM t
--;
SELECT reverse(c) FROM t
--;
SELECT concat(c,'a') FROM t
--;
SELECT CONCAT(c,'a') FROM t
--;
SELECT Concat_Ws(',',c) FROM t
--;
SELECT lower(c) FROM t
--;
SELECT lcase(c) FROM t
--;
SELECT upper(c) FROM t
--;
SELECT ucase(c) FROM t
--;
SELECT length(c) FROM t
--;
SELECT octet_length(c) FROM t
--;
SELECT char_length(c) FROM t
--;
SELECT character_length(c) FROM t
--;
SELECT bit_length(c) FROM t
--;
SELECT ascii(c) FROM t
--;
SELECT ord(c) FROM t
--;
SELECT hex(c) FROM t
--;
SELECT unhex(c) FROM t
--;
SELECT bin(a) FROM t
--;
SELECT oct(a) FROM t
--;
SELECT conv(a,10,2) FROM t
--;
SELECT ceil(a) FROM t
--;
SELECT ceiling(a) FROM t
--;
SELECT floor(a) FROM t
--;
SELECT round(a) FROM t
--;
SELECT round(a,1) FROM t
--;
SELECT truncate(a,1) FROM t
--;
SELECT abs(a) FROM t
--;
SELECT sign(a) FROM t
--;
SELECT pow(a,2) FROM t
--;
SELECT power(a,2) FROM t
--;
SELECT exp(a) FROM t
--;
SELECT ln(a) FROM t
--;
SELECT log(a) FROM t
--;
SELECT log(2,a) FROM t
--;
SELECT log2(a) FROM t
--;
SELECT log10(a) FROM t
--;
SELECT sqrt(a) FROM t
--;
SELECT sin(a) FROM t
--;
SELECT cos(a) FROM t
--;
SELECT tan(a) FROM t
--;
SELECT cot(a) FROM t
--;
SELECT asin(a) FROM t
--;
SELECT acos(a) FROM t
--;
SELECT atan(a) FROM t
--;
SELECT atan(a,b) FROM t
--;
SELECT atan2(a,b) FROM t
--;
SELECT pi() FROM t
--;
SELECT rand() FROM t
--;
SELECT rand(1) FROM t
--;
SELECT radians(a) FROM t
--;
SELECT degrees(a) FROM t
--;
SELECT crc32(c) FROM t
--;
SELECT md5(c) FROM t
--;
SELECT sha(c) FROM t
--;
SELECT sha1(c) FROM t
--;
SELECT sha2(c,256) FROM t
--;
SELECT greatest(a,b) FROM t
--;
SELECT least(a,b) FROM t
--;
SELECT interval(a,1,2) FROM t
--;
SELECT interval (a,1,2) FROM t
--;
SELECT field(a,1,2) FROM t
--;
SELECT elt(a,'x','y') FROM t
--;
SELECT find_in_set('a',c) FROM t
--;
SELECT make_set(a,'x') FROM t
--;
SELECT export_set(a,'x','y') FROM t
--;
SELECT format(a,2) FROM t
--;
SELECT format(a,2,'de_DE') FROM t
--;
SELECT lpad(c,1,'x') FROM t
--;
SELECT rpad(c,1,'x') FROM t
--;
SELECT ltrim(c) FROM t
--;
SELECT rtrim(c) FROM t
--;
SELECT space(a) FROM t
--;
SELECT strcmp(c,'x') FROM t
--;
SELECT quote(c) FROM t
--;
SELECT soundex(c) FROM t
--;
SELECT to_base64(c) FROM t
--;
SELECT from_base64(c) FROM t
--;
SELECT date(d) FROM t
--;
SELECT time(d) FROM t
--;
SELECT timestamp(d) FROM t
--;
SELECT timestamp(d,'1:1:1') FROM t
--;
SELECT year(d) FROM t
--;
SELECT month(d) FROM t
--;
SELECT day(d) FROM t
--;
SELECT dayofmonth(d) FROM t
--;
SELECT hour(d) FROM t
--;
SELECT minute(d) FROM t
--;
SELECT second(d) FROM t
--;
SELECT microsecond(d) FROM t
--;
SELECT quarter(d) FROM t
--;
SELECT week(d) FROM t
--;
SELECT week(d,1) FROM t
--;
SELECT weekofyear(d) FROM t
--;
SELECT weekday(d) FROM t
--;
SELECT yearweek(d) FROM t
--;
SELECT yearweek(d,1) FROM t
--;
SELECT dayname(d) FROM t
--;
SELECT monthname(d) FROM t
--;
SELECT dayofweek(d) FROM t
--;
SELECT dayofyear(d) FROM t
--;
SELECT last_day(d) FROM t
--;
SELECT to_days(d) FROM t
--;
SELECT to_seconds(d) FROM t
--;
SELECT from_days(a) FROM t
--;
SELECT unix_timestamp() FROM t
--;
SELECT unix_timestamp(d) FROM t
--;
SELECT from_unixtime(a) FROM t
--;
SELECT from_unixtime(a,'%Y') FROM t
--;
SELECT date_format(d,'%Y') FROM t
--;
SELECT time_format(d,'%H') FROM t
--;
SELECT str_to_date(c,'%Y') FROM t
--;
SELECT sec_to_time(a) FROM t
--;
SELECT time_to_sec(d) FROM t
--;
SELECT maketime(1,2,3) FROM t
--;
SELECT makedate(2020,1) FROM t
--;
SELECT datediff(d,d) FROM t
--;
SELECT timediff(d,d) FROM t
--;
SELECT subtime(d,'1') FROM t
--;
SELECT convert_tz(d,'+00:00','+01:00') FROM t
--;
SELECT period_add(a,1) FROM t
--;
SELECT period_diff(a,1) FROM t
--;
SELECT uuid() FROM t
--;
SELECT uuid_short() FROM t
--;
SELECT uuid_to_bin(c) FROM t
--;
SELECT uuid_to_bin(c,1) FROM t
--;
SELECT bin_to_uuid(c) FROM t
--;
SELECT is_uuid(c) FROM t
--;
SELECT inet_aton(c) FROM t
--;
SELECT inet_ntoa(a) FROM t
--;
SELECT inet6_aton(c) FROM t
--;
SELECT inet6_ntoa(c) FROM t
--;
SELECT is_ipv4(c) FROM t
--;
SELECT sleep(0) FROM t
--;
SELECT benchmark(1,1) FROM t
--;
SELECT charset(c) FROM t
--;
SELECT collation(c) FROM t
--;
SELECT coercibility(c) FROM t
--;
SELECT bit_count(a) FROM t
--;
SELECT compress(c) FROM t
--;
SELECT uncompress(c) FROM t
--;
SELECT uncompressed_length(c) FROM t
--;
SELECT aes_encrypt(c,'k') FROM t
--;
SELECT aes_decrypt(c,'k') FROM t
--;
SELECT random_bytes(4) FROM t
--;
SELECT statement_digest('select 1') FROM t
--;
SELECT get_lock('a',1) FROM t
--;
SELECT release_lock('a') FROM t
--;
SELECT release_all_locks() FROM t
--;
SELECT is_free_lock('a') FROM t
--;
SELECT is_used_lock('a') FROM t
--;
SELECT any_value(a) FROM t
--;
SELECT name_const('x',1) FROM t
--;
SELECT json_array(1,2) FROM t
--;
SELECT json_object('a',1) FROM t
--;
SELECT json_extract(j,'$.a') FROM t
--;
SELECT json_unquote(j) FROM t
--;
SELECT json_contains(j,'1') FROM t
--;
SELECT json_contains_path(j,'one','$.a') FROM t
--;
SELECT json_keys(j) FROM t
--;
SELECT json_search(j,'one','a') FROM t
--;
SELECT json_overlaps(j,j) FROM t
--;
SELECT json_set(j,'$.a',1) FROM t
--;
SELECT json_insert(j,'$.a',1) FROM t
--;
SELECT json_replace(j,'$.a',1) FROM t
--;
SELECT json_remove(j,'$.a') FROM t
--;
SELECT json_array_append(j,'$',1) FROM t
--;
SELECT json_array_insert(j,'$[0]',1) FROM t
--;
SELECT json_merge(j,j) FROM t
--;
SELECT json_merge_patch(j,j) FROM t
--;
SELECT json_merge_preserve(j,j) FROM t
--;
SELECT json_depth(j) FROM t
--;
SELECT json_length(j) FROM t
--;
SELECT json_type(j) FROM t
--;
SELECT json_valid(j) FROM t
--;
SELECT json_quote(c) FROM t
--;
SELECT json_pretty(j) FROM t
--;
SELECT json_storage_size(j) FROM t
--;
SELECT json_schema_valid('{}',j) FROM t
--;
SELECT regexp_instr(c,'a') FROM t
--;
SELECT regexp_substr(c,'a') FROM t
--;
SELECT regexp_replace(c,'a','b') FROM t
--;
SELECT regexp_like(c,'a','i') FROM t
--;
SELECT st_astext(point(1,2)) FROM t
--;
SELECT st_geomfromtext('POINT(1 1)') FROM t
--;
SELECT st_x(point(1,2)) FROM t
--;
SELECT point(1,2) FROM t
--;
SELECT linestring(point(1,2),point(2,3)) FROM t
--;
SELECT count(*) FROM t
--;
SELECT count( * ) FROM t
--;
SELECT count(a) FROM t
--;
SELECT count(distinct a) FROM t
--;
SELECT count(distinct a,b) FROM t
--;
SELECT COUNT(DISTINCT a) FROM t
--;
SELECT count(all a) FROM t
--;
SELECT sum(a) FROM t
--;
SELECT sum(distinct a) FROM t
--;
SELECT avg(a) FROM t
--;
SELECT min(a) FROM t
--;
SELECT max(a) FROM t
--;
SELECT max(distinct a) FROM t
--;
SELECT bit_and(a) FROM t
--;
SELECT bit_or(a) FROM t
--;
SELECT bit_xor(a) FROM t
--;
SELECT std(a) FROM t
--;
SELECT stddev(a) FROM t
--;
SELECT stddev_pop(a) FROM t
--;
SELECT stddev_samp(a) FROM t
--;
SELECT variance(a) FROM t
--;
SELECT var_pop(a) FROM t
--;
SELECT var_samp(a) FROM t
--;
SELECT group_concat(a) FROM t
--;
SELECT group_concat(distinct a order by b desc, a separator '; ') FROM t
--;
SELECT group_concat(a,b order by 1) FROM t
--;
SELECT group_concat(a separator ',') FROM t
--;
SELECT json_arrayagg(a) FROM t
--;
SELECT json_objectagg(c,a) FROM t
--;
SELECT json_objectagg(c:a) FROM t
--;
SELECT count(*) over () FROM t
--;
SELECT sum(a) over (partition by b order by a) FROM t
--;
SELECT sum(a) over (order by a rows unbounded preceding) FROM t
--;
SELECT sum(a) over (order by a rows between 1 preceding and current row) FROM t
--;
SELECT sum(a) over (order by d range between interval 1 day preceding and unbounded following) FROM t
--;
SELECT sum(a) over (order by a desc rows between 2 following and 3 following) FROM t
--;
SELECT row_number() over (order by a) FROM t
--;
SELECT rank() over (order by a) FROM t
--;
SELECT ntile(4) over (order by a) FROM t
--;
SELECT lag(a) over (order by a) FROM t
--;
SELECT lag(a,1) over (order by a) FROM t
--;
SELECT lag(a,1,0) over (order by a) FROM t
--;
SELECT lead(a,2) respect nulls over (order by a) FROM t
--;
SELECT lead(a,2) ignore nulls over (order by a) FROM t
--;
SELECT first_value(a) over (order by a) FROM t
--;
SELECT nth_value(a,2) over (order by a) FROM t
--;
SELECT nth_value(a,2) from first over (order by a) FROM t
--;
SELECT nth_value(a,2) from last over (order by a) FROM t
--;
SELECT date '2020-01-01' FROM t
--;
SELECT time '10:00:00' FROM t
--;
SELECT timestamp '2020-01-01 00:00:00' FROM t
--;
SELECT {d '2020-01-01'} FROM t
--;
SELECT {t '10:00:00'} FROM t
--;
SELECT {ts '2020-01-01 00:00:00'} FROM t
--;
SELECT {fn now()} FROM t
--;
SELECT {x a} FROM t
--;
SELECT grouping(a) FROM t
--;
SELECT values(a) FROM t
--;
SELECT a is null is null FROM t
--;
SELECT a = b = 1 FROM t
--;
SELECT a < b < 1 FROM t
--;
SELECT (a = b) = 1 FROM t
--;
SELECT 1 + 2 * 3 FROM t
--;
SELECT (1 + 2) * 3 FROM t
--;
SELECT 1 - (2 - 3) FROM t
--;
SELECT - a + b FROM t
--;
SELECT -a * b FROM t
--;
SELECT not a is null FROM t
--;
SELECT a in (1,2) is true FROM t
--;
SELECT a like c like 1 FROM t
--;
SELECT a between 1 and 2 and b FROM t
--;
SELECT a between b and b or 1 FROM t
--;
SELECT a between 1 and 2 = 1 FROM t
--;
SELECT a or b and 1 xor 0 FROM t
--;
SELECT binary a = b FROM t
--;
SELECT ! a + 1 FROM t
--;
SELECT !a is null FROM t
--;
SELECT ~a + 1 FROM t
--;
SELECT a ^ b * 2 FROM t
--;
SELECT a | b & 1 FROM t
--;
SELECT a << 1 + 1 FROM t
--;
SELECT -a ^ 2 FROM t
--;
SELECT a collate utf8mb4_bin = 1 FROM t
--;
SELECT a = b collate utf8mb4_bin FROM t
--;
SELECT a || b collate utf8mb4_bin FROM t
--;
SELECT d + interval 1 day + interval 2 day FROM t
--;
SELECT - interval 1 day + d FROM t
--;
SELECT a div b mod 2 FROM t
--;
SELECT a = 1 in (0,1) FROM t
--;
SELECT a like 'x' = 1 FROM t
--;
SELECT a regexp 'x' = 1 FROM t
--;
SELECT not not a FROM t
--;
SELECT not !a FROM t
--;
SELECT a is not null and b is null FROM t
--;
SELECT a and not b FROM t
--;
SELECT 1 = not a FROM t
--;
SELECT 1 + !a FROM t
--;
SELECT case when a = 1 then (select max(id) from t) else 'x' end FROM t
--;
SELECT nosuchfunc(a) FROM t
--;
SELECT ask.nosuchfunc(a) FROM t
--;
SELECT ask.now() FROM t
--;
SELECT count (a) FROM t
--;
SELECT count (*) FROM t
--;
SELECT sum (a) FROM t
--;
SELECT now(7) FROM t
--;
SELECT sum(a) + 1 FROM t
--;
SELECT `count`(a) FROM t
--;
SELECT date_add(d, interval -1 day) FROM t
--;
SELECT date_add(d, interval a+1 day) FROM t
--;
SELECT interval a+1 day + d FROM t
--;
SELECT statement_digest_text('select 1') FROM t
--;
SELECT elt(1, 'a' , 'b' ) FROM t
--;
SELECT +a FROM t
--;
SELECT +a+1 FROM t
--;
SELECT +(a) FROM t
--;
SELECT +'x' FROM t
--;
SELECT + a FROM t
--;
SELECT 'x' + 1 FROM t
--;
SELECT ('x') FROM t
--;
SELECT (1) FROM t
--;
SELECT ((a+1)) FROM t
--;
SELECT (a)+1 FROM t
--;
SELECT a.b FROM t
--;
SELECT x'41' FROM t
--;
SELECT X'41' FROM t
--;
SELECT _utf8mb4 'a' FROM t
--;
SELECT _utf8mb4 0x41 FROM t
--;
SELECT _utf8mb4 b'1000001' FROM t
--;
SELECT _latin1 0xE9 FROM t
--;
SELECT _nosuch'a' FROM t
--;
SELECT _utf8mb4 FROM t
--;
SELECT _utf8 'a' FROM t
--;
SELECT n'a' 'b' FROM t
--;
SELECT 'a' "b" FROM t
--;
SELECT 'a'
'b' FROM t
--;
SELECT 'a' /* x */ 'b' FROM t
--;
SELECT 'a' N'b' FROM t
--;
SELECT 'a\zb' FROM t
--;
SELECT 'a\%b\_c\qd' FROM t
--;
SELECT 'a\Z\b\t\r\0' FROM t
--;
SELECT 'a''b' FROM t
--;
SELECT "a""b" FROM t
--;
SELECT "a'b" FROM t
--;
SELECT 'a"b' FROM t
--;
SELECT .5e3 FROM t
--;
SELECT 1e FROM t
--;
SELECT 1e+ FROM t
--;
SELECT 1e+2 FROM t
--;
SELECT 1.e2 FROM t
--;
SELECT 1.5e-3 FROM t
--;
SELECT 1a FROM t
--;
SELECT a1 FROM t
--;
SELECT `a`.b FROM t
--;
SELECT 1.a FROM t
--;
SELECT 0x FROM t
--;
SELECT 0x4 FROM t
--;
SELECT 0x414 FROM t
--;
SELECT 0xG FROM t
--;
SELECT 0X41 FROM t
--;
SELECT x'4' FROM t
--;
SELECT b'12' FROM t
--;
SELECT b'' FROM t
--;
SELECT x'' FROM t
--;
SELECT 0b FROM t
--;
SELECT 0b2 FROM t
--;
SELECT 0B1 FROM t
--;
SELECT b'100000001' FROM t
--;
SELECT @@global.a.b FROM t
--;
SELECT @@a.b FROM t
--;
SELECT @@global.key_buffer_size FROM t
--;
SELECT @@default.key_buffer_size FROM t
--;
SELECT @@`sql_mode` FROM t
--;
SELECT @@session.`sql_mode` FROM t
--;
SELECT @@ sql_mode FROM t
--;
SELECT @ a FROM t
--;
SELECT @ FROM t
--;
SELECT @a.b FROM t
--;
SELECT @a$b FROM t
--;
SELECT @'' FROM t
--;
SELECT @"x y" FROM t
--;
SELECT @b:=a+1 FROM t
--;
SELECT @b := a and 1 FROM t
--;
SELECT interval 1 day + d * 2 FROM t
--;
SELECT interval 1 day + d + 1 FROM t
--;
SELECT interval 1 day - d FROM t
--;
SELECT 1 + interval 1 day + d FROM t
--;
SELECT interval (1) day + d FROM t
--;
SELECT interval (1,2) FROM t
--;
SELECT interval (1) FROM t
--;
SELECT interval (1) + 2 day + d FROM t
--;
SELECT d + interval 1 day * 2 FROM t
--;
SELECT d * 2 + interval 1 day FROM t
--;
SELECT d + (interval 1 day) FROM t
--;
SELECT interval 1 day FROM t
--;
SELECT interval 1 sql_tsi_day + d FROM t
--;
SELECT interval 1 sql_tsi_microsecond + d FROM t
--;
SELECT date_add(d, interval 1 sql_tsi_hour) FROM t
--;
SELECT timestampadd(day_hour,1,d) FROM t
--;
SELECT timestampadd(frac_second,1,d) FROM t
--;
SELECT timestampadd(foo,1,d) FROM t
--;
SELECT c like 'a' + 1 FROM t
--;
SELECT c like 'a' || 'b' FROM t
--;
SELECT c like 'a' | 1 FROM t
--;
SELECT c like 'a' = 1 FROM t
--;
SELECT c like 'a' escape 'b' = 1 FROM t
--;
SELECT c like 'a' escape 'b' + 1 FROM t
--;
SELECT c like (a) escape concat('a') FROM t
--;
SELECT c like binary 'a' FROM t
--;
SELECT c like -a FROM t
--;
SELECT c like a collate utf8mb4_bin FROM t
--;
SELECT c like 'a' collate utf8mb4_bin escape 'x' FROM t
--;
SELECT c not like 'a' like 'b' FROM t
--;
SELECT c regexp 'a' + 1 FROM t
--;
SELECT c regexp 'a' collate utf8mb4_bin FROM t
--;
SELECT c regexp 'a' regexp 'b' FROM t
--;
SELECT c sounds like 'a' + 1 FROM t
--;
SELECT c sounds like 'a' = 1 FROM t
--;
SELECT not c sounds like 'a' FROM t
--;
SELECT c not sounds like 'a' FROM t
--;
SELECT a between 1 and 2 between 0 and 1 FROM t
--;
SELECT a between 1 and not 2 FROM t
--;
SELECT a between 1 and 2 + 3 FROM t
--;
SELECT a between 1 | 2 and 3 | 4 FROM t
--;
SELECT a between 1 and 2 like 3 FROM t
--;
SELECT a between 1 and 2 and 3 and 4 FROM t
--;
SELECT a in (1) in (1) FROM t
--;
SELECT a in () FROM t
--;
SELECT a in (1,(2)) FROM t
--;
SELECT a in ((1),(2)) FROM t
--;
SELECT a in ((select 1)) FROM t
--;
SELECT a in ((select 1),2) FROM t
--;
SELECT a in (select 1 union select 2) FROM t
--;
SELECT a in ((select 1) union (select 2)) FROM t
--;
SELECT a in (values row(1)) FROM t
--;
SELECT a in (table t) FROM t
--;
SELECT a in (with c as (select 1) select * from c) FROM t
--;
SELECT a in t FROM t
--;
SELECT a + 1 in (1) FROM t
--;
SELECT a = 1 is null FROM t
--;
SELECT a is null = 1 FROM t
--;
SELECT a is null and 1 FROM t
--;
SELECT a is not null is not null FROM t
--;
SELECT a = b is true FROM t
--;
SELECT a is true = 1 FROM t
--;
SELECT a not is null FROM t
--;
SELECT not a is true FROM t
--;
SELECT not a between 1 and 2 FROM t
--;
SELECT not a like 'x' FROM t
--;
SELECT not a + 1 FROM t
--;
SELECT -a is null FROM t
--;
SELECT - - a FROM t
--;
SELECT --a FROM t
--;
SELECT -+a FROM t
--;
SELECT +-a FROM t
--;
SELECT -+-a FROM t
--;
SELECT !-a FROM t
--;
SELECT -!a FROM t
--;
SELECT ~-a FROM t
--;
SELECT !!a FROM t
--;
SELECT !~a FROM t
--;
SELECT ! not a FROM t
--;
SELECT !(not a) FROM t
--;
SELECT - not a FROM t
--;
SELECT not - a FROM t
--;
SELECT a - -1 FROM t
--;
SELECT a--1 FROM t
--;
SELECT a -- 1
-1 FROM t
--;
SELECT a# x
+1 FROM t
--;
SELECT a /* x */ + 1 FROM t
--;
SELECT binary a + 1 FROM t
--;
SELECT binary a like b FROM t
--;
SELECT binary -a FROM t
--;
SELECT -binary a FROM t
--;
SELECT binary binary a FROM t
--;
SELECT binary a collate utf8mb4_bin FROM t
--;
SELECT binary a -> '$.x' FROM t
--;
SELECT !a collate utf8mb4_bin FROM t
--;
SELECT -a collate utf8mb4_bin FROM t
--;
SELECT a collate utf8mb4_bin collate utf8mb4_bin FROM t
--;
SELECT 'a' collate utf8mb4_bin like 'b' FROM t
--;
SELECT a || b && 1 FROM t
--;
SELECT a xor b or 1 FROM t
--;
SELECT a xor b xor 1 FROM t
--;
SELECT a xor b and 1 FROM t
--;
SELECT a and b xor 1 FROM t
--;
SELECT a or b xor 1 FROM t
--;
SELECT a = all (select 1) FROM t
--;
SELECT a <=> all (select 1) FROM t
--;
SELECT a <=> any (select 1) FROM t
--;
SELECT a + 1 > all (select 1) FROM t
--;
SELECT a = any (table t) FROM t
--;
SELECT a = any (values row(1)) FROM t
--;
SELECT a = any ((select 1)) FROM t
--;
SELECT a = any (1) FROM t
--;
SELECT any (select 1) = a FROM t
--;
SELECT a = all (select 1) = 1 FROM t
--;
SELECT a := 1 FROM t
--;
SELECT a = @b := 1 FROM t
--;
SELECT @b := @c := 1 FROM t
--;
SELECT @b := a = 1 FROM t
--;
SELECT 1 = @b := 2 FROM t
--;
SELECT (@b := 1) + 1 FROM t
--;
SELECT a * b / 2 % 3 div 4 FROM t
--;
SELECT a + b - 1 FROM t
--;
SELECT a - b - 1 FROM t
--;
SELECT a & b | 1 FROM t
--;
SELECT a | b ^ 1 FROM t
--;
SELECT a ^ b ^ 1 FROM t
--;
SELECT a >> 1 << 2 FROM t
--;
SELECT a << 1 & 3 FROM t
--;
SELECT a < b = 1 FROM t
--;
SELECT a = b < 1 FROM t
--;
SELECT a <> b != 1 FROM t
--;
SELECT a mod b * 2 FROM t
--;
SELECT a mod (b) FROM t
--;
SELECT mod (a,b) FROM t
--;
SELECT mod(a) FROM t
--;
SELECT a -> '$.x' = 1 FROM t
--;
SELECT a -> '$.x' -> '$.y' FROM t
--;
SELECT (a) -> '$.x' FROM t
--;
SELECT a -> x FROM t
--;
SELECT a -> "$.x" FROM t
--;
SELECT a->>"$.x" FROM t
--;
SELECT a -> '$.x' 'y' FROM t
--;
SELECT j -> '$.x' + 1 FROM t
--;
SELECT - j -> '$.x' FROM t
--;
SELECT ask.t.j -> '$.x' FROM t
--;
SELECT a . b FROM t
--;
SELECT t . a FROM t
--;
SELECT t.`a` FROM t
--;
SELECT `t` . `a` FROM t
--;
SELECT .a FROM t
--;
SELECT .t.a FROM t
--;
SELECT row(1) FROM t
--;
SELECT row(1,2) FROM t
--;
SELECT (1,2) FROM t
--;
SELECT row (1,2) FROM t
--;
SELECT exists (table t) FROM t
--;
SELECT exists (values row(1)) FROM t
--;
SELECT exists ((select 1)) FROM t
--;
SELECT exists (select 1 union select 2) FROM t
--;
SELECT exists (1) FROM t
--;
SELECT not exists (select 1) and 1 FROM t
--;
SELECT (select 1) + 1 FROM t
--;
SELECT (select 1,2) = (1,2) FROM t
--;
SELECT ((select 1)) FROM t
--;
SELECT ((select 1) union (select 2)) FROM t
--;
SELECT (select 1) union (select 2) FROM t
--;
SELECT (table t) FROM t
--;
SELECT (values row(1)) FROM t
--;
SELECT (select 1) limit 1 FROM t
--;
SELECT case when 1 then 2 end + 1 FROM t
--;
SELECT case end FROM t
--;
SELECT case else 1 end FROM t
--;
SELECT case a when 1 then 2 else 3 FROM t
--;
SELECT if (a,1,2) FROM t
--;
SELECT if(a,1) FROM t
--;
SELECT if(a,b,c,d) FROM t
--;
SELECT left (c,1) FROM t
--;
SELECT right (c,1) FROM t
--;
SELECT insert (c,1,1,'x') FROM t
--;
SELECT replace (c,1,1) FROM t
--;
SELECT repeat (c,1) FROM t
--;
SELECT char (77) FROM t
--;
SELECT convert (a, char) FROM t
--;
SELECT cast (a as char) FROM t
--;
SELECT extract (day from d) FROM t
--;
SELECT trim ('a' from c) FROM t
--;
SELECT position ('a' in c) FROM t
--;
SELECT position('a','b') FROM t
--;
SELECT position(a in b in c) FROM t
--;
SELECT position(a or b in c) FROM t
--;
SELECT substring (c,1) FROM t
--;
SELECT substring(c) FROM t
--;
SELECT substring(c from 1, 2) FROM t
--;
SELECT substring(c for 2) FROM t
--;
SELECT substr (c, 1) FROM t
--;
SELECT mid (c,1,1) FROM t
--;
SELECT date_add (d, interval 1 day) FROM t
--;
SELECT adddate (d, 1) FROM t
--;
SELECT curdate () FROM t
--;
SELECT curtime () FROM t
--;
SELECT group_concat (a) FROM t
--;
SELECT max (a) FROM t
--;
SELECT std (a) FROM t
--;
SELECT bit_and (a) FROM t
--;
SELECT var_pop (a) FROM t
--;
SELECT json_arrayagg (a) FROM t
--;
SELECT st_collect (a) FROM t
--;
SELECT row_number () FROM t
--;
SELECT row_number() over w FROM t
--;
SELECT row_number ( ) over () FROM t
--;
SELECT rank(a) over () FROM t
--;
SELECT values (a) FROM t
--;
SELECT default (a) FROM t
--;
SELECT date (d) FROM t
--;
SELECT time (d) FROM t
--;
SELECT timestamp (d) FROM t
--;
SELECT year (d) FROM t
--;
SELECT day (d) FROM t
--;
SELECT hour (d) FROM t
--;
SELECT week (d) FROM t
--;
SELECT quarter (d) FROM t
--;
SELECT interval(1,2) FROM t
--;
SELECT database () FROM t
--;
SELECT schema () FROM t
--;
SELECT user () FROM t
--;
SELECT current_user () FROM t
--;
SELECT version () FROM t
--;
SELECT utc_date () FROM t
--;
SELECT utc_timestamp () FROM t
--;
SELECT coalesce (a,1) FROM t
--;
SELECT reverse (c) FROM t
--;
SELECT charset (c) FROM t
--;
SELECT collation (c) FROM t
--;
SELECT ascii (c) FROM t
--;
SELECT password (c) FROM t
--;
SELECT password(c) FROM t
--;
SELECT old_password(c) FROM t
--;
SELECT format (a,1) FROM t
--;
SELECT truncate (a,1) FROM t
--;
SELECT log (a) FROM t
--;
SELECT microsecond (d) FROM t
--;
SELECT minute (d) FROM t
--;
SELECT second (d) FROM t
--;
SELECT month (d) FROM t
--;
SELECT weight_string (c) FROM t
--;
SELECT weight_string(c as char(2) level 1) FROM t
--;
SELECT geometrycollection() FROM t
--;
SELECT geomcollection() FROM t
--;
SELECT geometrycollection (point(1,1)) FROM t
--;
SELECT linestring (point(1,1),point(2,2)) FROM t
--;
SELECT point (1,1) FROM t
--;
SELECT polygon(a) FROM t
--;
SELECT multipoint(a) FROM t
--;
SELECT contains(a,b) FROM t
--;
SELECT json_value (j,'$.a') FROM t
--;
SELECT json_value(j, a) FROM t
--;
SELECT json_value(j, '$.a' null on error null on empty) FROM t
--;
SELECT json_value(j, '$.a' returning varchar(10)) FROM t
--;
SELECT json_value(j, '$.a' returning char(10) charset utf8mb4) FROM t
--;
SELECT json_value(j, '$.a' default -1 on empty) FROM t
--;
SELECT json_value(j, '$.a' default (1) on empty) FROM t
--;
SELECT json_value(j, '$.a' default 1+1 on empty) FROM t
--;
SELECT json_value(j, '$.a' default null on empty) FROM t
--;
SELECT grouping(a,b) FROM t
--;
SELECT grouping (a) FROM t
--;
SELECT any_value (a) FROM t
--;
SELECT cast(a as int) FROM t
--;
SELECT cast(a as varchar(10)) FROM t
--;
SELECT cast(a as signed array) FROM t
--;
SELECT cast(a as char(10) array) FROM t
--;
SELECT cast(a as decimal(70,2)) FROM t
--;
SELECT cast(a as decimal(10,20)) FROM t
--;
SELECT cast(a as datetime(7)) FROM t
--;
SELECT cast(a as float(60)) FROM t
--;
SELECT cast(a as float(1,2)) FROM t
--;
SELECT cast(a as double(1,2)) FROM t
--;
SELECT cast(a as double precision) FROM t
--;
SELECT cast(a as binary varying) FROM t
--;
SELECT cast(a as character(10)) FROM t
--;
SELECT cast(a as national char(10)) FROM t
--;
SELECT cast(a as char(10) binary ascii) FROM t
--;
SELECT cast(a as char(10) collate utf8mb4_bin) FROM t
--;
SELECT cast(a as char character set utf8mb4 collate utf8mb4_bin) FROM t
--;
SELECT cast(a as char byte) FROM t
--;
SELECT cast(a as char charset utf8mb4 binary) FROM t
--;
SELECT cast(a as char charset 'utf8mb4') FROM t
--;
SELECT cast(a as point) FROM t
--;
SELECT cast(a as geometrycollection) FROM t
--;
SELECT cast(a as geometry) FROM t
--;
SELECT convert(a, char ascii) FROM t
--;
SELECT convert(a using 'utf8mb4') FROM t
--;
SELECT convert(a using default) FROM t
--;
SELECT convert(a, varchar(10)) FROM t
--;
SELECT char(1,2,3) FROM t
--;
SELECT char() FROM t
--;
SELECT char(1 using binary) FROM t
--;
SELECT char(1 using ascii) FROM t
--;
SELECT char(1 using default) FROM t
--;
SELECT trim(both) FROM t
--;
SELECT trim(a from b from c) FROM t
--;
SELECT trim(both 'a' + 1 from c) FROM t
--;
SELECT extract(sql_tsi_day from d) FROM t
--;
SELECT get_format(year,'EUR') FROM t
--;
SELECT get_format(date, a) FROM t
--;
SELECT get_format (date,'EUR') FROM t
--;
SELECT match(c) against (a) FROM t
--;
SELECT match(c) against ('a' 'b') FROM t
--;
SELECT match(c) against ('a' + 1) FROM t
--;
SELECT match(c) against (concat('a','b') in boolean mode) FROM t
--;
SELECT match(t.c) against ('a') > 0 FROM t
--;
SELECT match c, a against ('a') FROM t
--;
SELECT match (c), a against ('a') FROM t
--;
SELECT match (c, a) against ('a') FROM t
--;
SELECT match(c) against 'a' FROM t
--;
SELECT match(c+1) against ('a') FROM t
--;
SELECT count(a,b) FROM t
--;
SELECT count() FROM t
--;
SELECT count(all *) FROM t
--;
SELECT count(distinct *) FROM t
--;
SELECT count(distinct a b) FROM t
--;
SELECT sum(all a) FROM t
--;
SELECT sum(distinct all a) FROM t
--;
SELECT sum(a,b) FROM t
--;
SELECT sum() FROM t
--;
SELECT avg(distinct a) FROM t
--;
SELECT min(distinct a) FROM t
--;
SELECT stddev_samp(distinct a) FROM t
--;
SELECT group_concat() FROM t
--;
SELECT group_concat(a, b separator a) FROM t
--;
SELECT group_concat(all a) FROM t
--;
SELECT group_concat(a order by b limit 1) FROM t
--;
SELECT group_concat(a separator 0x41) FROM t
--;
SELECT group_concat(a separator N'x') FROM t
--;
SELECT group_concat(a separator 'a' 'b') FROM t
--;
SELECT group_concat(a) over () FROM t
--;
SELECT json_arrayagg(distinct a) FROM t
--;
SELECT json_objectagg(a) FROM t
--;
SELECT bit_xor(distinct a) FROM t
--;
SELECT count(distinct a) over () FROM t
--;
SELECT sum(a) over FROM t
--;
SELECT sum(a) over w1 FROM t
--;
SELECT sum(a) over (w1) FROM t
--;
SELECT sum(a) over (rows 1 preceding) FROM t
--;
SELECT sum(a) over (order by a rows current row) FROM t
--;
SELECT sum(a) over (order by a rows between current row and 1 following) FROM t
--;
SELECT sum(a) over (order by a rows 1 following) FROM t
--;
SELECT sum(a) over (order by a rows between unbounded following and 1 following) FROM t
--;
SELECT sum(a) over (order by a rows between 1 following and 1 preceding) FROM t
--;
SELECT sum(a) over (order by a rows between 1+1 preceding and current row) FROM t
--;
SELECT sum(a) over (order by a rows between ? preceding and current row) FROM t
--;
SELECT sum(a) over (order by a rows between a preceding and current row) FROM t
--;
SELECT sum(a) over (order by a range between 1.5 preceding and current row) FROM t
--;
SELECT sum(a) over (order by a range between a preceding and current row) FROM t
--;
SELECT sum(a) over (order by a groups 1 preceding) FROM t
--;
SELECT sum(a) over (order by a rows 1 preceding exclude current row) FROM t
--;
SELECT sum(a) over (order by a rows 1 preceding exclude no others) FROM t
--;
SELECT lag(a) over () + 1 FROM t
--;
SELECT lag(a) FROM t
--;
SELECT lag(a,-1) over () FROM t
--;
SELECT lag(a,?) over () FROM t
--;
SELECT lag(a,b) over () FROM t
--;
SELECT lag(a,1+1) over () FROM t
--;
SELECT lag(a,null) over () FROM t
--;
SELECT lag(a,1,2,3) over () FROM t
--;
SELECT ntile(null) over () FROM t
--;
SELECT ntile(a) over () FROM t
--;
SELECT ntile(?) over () FROM t
--;
SELECT ntile() over () FROM t
--;
SELECT nth_value(a) over () FROM t
--;
SELECT nth_value(a,null) over () FROM t
--;
SELECT first_value(a) respect nulls over () FROM t
--;
SELECT first_value(a) from first over () FROM t
--;
SELECT nth_value(a,1) from first respect nulls over () FROM t
--;
SELECT now() over () FROM t
--;
SELECT nosuch(a) over () FROM t
--;
SELECT date'2020-01-01' FROM t
--;
SELECT date "2020-01-01" FROM t
--;
SELECT date '2020-13-01' FROM t
--;
SELECT date 'x' FROM t
--;
SELECT date('x') FROM t
--;
SELECT timestamp'2020-01-01 01:01:01' FROM t
--;
SELECT time 'x' FROM t
--;
SELECT datetime '2020-01-01' FROM t
--;
SELECT {d 1} FROM t
--;
SELECT {d '2020-01-01' } FROM t
--;
SELECT {ts 'x'} FROM t
--;
SELECT {} FROM t
--;
SELECT {x 1} FROM t
--;
SELECT {x 1, 2} FROM t
--;
SELECT {fn} FROM t
--;
SELECT ? FROM t
--;
SELECT ? + 1 FROM t
--;
SELECT 'a' 'b' + 1 FROM t
--;
SELECT null is null FROM t
--;
SELECT nUlL FROM t
--;
SELECT tRue FROM t
--;
SELECT -true FROM t
--;
SELECT default FROM t
--;
SELECT default(t.a) FROM t
--;
SELECT default(1) FROM t
--;
SELECT values(t.a) FROM t
--;
SELECT values(ask.t.a) FROM t
--;
SELECT distinct a FROM t
--;
SELECT a b FROM t
--;
SELECT a 'b' FROM t
--;
SELECT a "b" FROM t
--;
SELECT a `b` FROM t
--;
SELECT a as 'b' FROM t
--;
SELECT a as "b" FROM t
--;
SELECT a as b.c FROM t
--;
SELECT a as 1 FROM t
--;
SELECT a as '' FROM t
--;
SELECT a as ' x' FROM t
--;
SELECT a as 'x ' FROM t
--;
SELECT a as `x ` FROM t
--;
SELECT a as ` x` FROM t
--;
SELECT a as `` FROM t
--;
SELECT 'x' as x FROM t
--;
SELECT `*` FROM t
--;
SELECT t.* FROM t
--;
SELECT * FROM t
--;
SELECT *, a FROM t
--;
SELECT a, * FROM t
--;
SELECT ask.t.* FROM t
--;
SELECT `a FROM t
--;
SELECT 'a FROM t
--;
SELECT /* x FROM t
--;
SELECT /* x */ 1 FROM t
--;
SELECT /*! 1 */ FROM t
--;
SELECT /*!1 */ FROM t
--;
SELECT /*!80000 1 */ FROM t
--;
SELECT /*!080000 1 */ FROM t
--;
SELECT /*!99999 9*/ 1 FROM t
--;
SELECT /*!999999 9*/ 1 FROM t
--;
SELECT /*!80413 1*/ FROM t
--;
SELECT /*!80414 9*/1 FROM t
--;
SELECT /*!80400 1*/ FROM t
--;
SELECT /*!50001 1*/ FROM t
--;
SELECT /*!800001*/ FROM t
--;
SELECT /*!8000 1*/ FROM t
--;
SELECT /*!80000 1 /* x */ */ FROM t
--;
SELECT /*!80000 1 /*!80000 + 1*/ */ FROM t
--;
SELECT /*!80000 1 /*!99999 + 1*/ */ FROM t
--;
SELECT /*!99999 1 /* x */ 2 */ 3 FROM t
--;
SELECT /*!99999 1 /*!99999 x */ 2 */ 3 FROM t
--;
SELECT /*!80000 1 FROM t
--;
SELECT /*!80000 'a*/b' */ FROM t
--;
SELECT /*!99999 'a*/ 5 FROM t
--;
SELECT /**/1 FROM t
--;
SELECT /*/1 FROM t
--;
SELECT /*/*/1 FROM t
--;
SELECT /*+ x */ 1 FROM t
--;
SELECT 1 /*+ x */ FROM t
--;
SELECT a/*!80000 +1*/ /*!80000 +2*/ FROM t
--;
SELECT 1 -- x FROM t
--;
SELECT 1 --x FROM t
--;
SELECT 1 #x FROM t
--;
SELECT 1 -- FROM t
--;
SELECT 1 --
 FROM t
--;
SELECT 1; FROM t
--;
SELECT 1 ;  FROM t
--;
SELECT 1 ;; FROM t
--;
SELECT 1; x FROM t
--;
SELECT 1 \ FROM t
--;
SELECT 1 ^ FROM t
--;
SELECT 1 : 2 FROM t
--;
SELECT 1 := 2 FROM t
--;
SELECT $a FROM t
--;
SELECT $$ FROM t
--;
SELECT a$b FROM t
--;
SELECT € FROM t
--;
SELECT é FROM t
--;
SELECT a€b FROM t
--;
SELECT 1 $ FROM t
--;
SELECT "a FROM t
--;
SELECT sqrt(4 FROM t
--;
SELECT f(a b) FROM t
--;
SELECT f(a as b) FROM t
--;
SELECT f(a b, c d) FROM t
--;
SELECT f(distinct a) FROM t
--;
SELECT f(*) FROM t
--;
SELECT abs(a, b) FROM t
--;
SELECT abs() FROM t
--;
SELECT abs(*) FROM t
--;
SELECT concat() FROM t
--;
SELECT nullif(a) FROM t
--;
SELECT coalesce() FROM t
--;
SELECT round() FROM t
--;
SELECT round(a,b,c) FROM t
--;
SELECT now(a) FROM t
--;
SELECT now(1+1) FROM t
--;
SELECT now(-1) FROM t
--;
SELECT now(null) FROM t
--;
SELECT now(6) FROM t
--;
SELECT sysdate(a) FROM t
--;
SELECT curtime(7) FROM t
--;
SELECT utc_time(7) FROM t
--;
SELECT current_timestamp(a) FROM t
--;
SELECT current_timestamp (3) FROM t
--;
SELECT current_date () FROM t
--;
SELECT localtime () FROM t
--;
SELECT pi(1) FROM t
--;
SELECT rand(a,b) FROM t
--;
SELECT last_insert_id(1,2) FROM t
--;
SELECT json_object(a) FROM t
--;
SELECT json_object(a,b) FROM t
--;
SELECT json_extract(a) FROM t
--;
SELECT json_depth(a,b) FROM t
--;
SELECT field(a) FROM t
--;
SELECT elt(a) FROM t
--;
SELECT interval(a) FROM t
--;
SELECT greatest(a) FROM t
--;
SELECT make_set(a) FROM t
--;
SELECT export_set(a,b) FROM t
--;
SELECT export_set(a,b,c,d,e,f) FROM t
--;
SELECT log(a,b,c) FROM t
--;
SELECT atan(a,b,c) FROM t
--;
SELECT week(d,1,2) FROM t
--;
SELECT unix_timestamp(a,b) FROM t
--;
SELECT from_unixtime() FROM t
--;
SELECT char_length() FROM t
--;
SELECT concat_ws(a) FROM t
--;
SELECT ask.abs(a) FROM t
--;
SELECT `abs`(a) FROM t
--;
SELECT `concat`(a,1) FROM t
--;
SELECT `now`() FROM t
--;
SELECT `nosuch`(a) FROM t
--;
SELECT ask.`nosuch`(a) FROM t
--;
SELECT t.a.b.c FROM t
--;
SELECT sql_no_cache FROM t
--;
SELECT sql_no_cache a FROM t
--;
SELECT sql_buffer_result FROM t
--;
SELECT sql_no_cache sql_no_cache a FROM t
--;
SELECT distinct distinct a FROM t
--;
SELECT distinct all a FROM t
--;
SELECT all all a FROM t
--;
SELECT straight_join straight_join a FROM t
--;
SELECT 1 union
--;
SELECT 1 from FROM t
--;
SELECT 1 from dual, t
--;
SELECT 1 from dual d
--;
SELECT 1 from (dual)
--;
SELECT 1 from t, dual
--;
SELECT 1 from t t t
--;
SELECT 1 from t as
--;
SELECT 1 into @x
--;
SELECT 1 into @x, @y
--;
SELECT 1 into x
--;
SELECT 1 into outfile 'x'
--;
SELECT 1 into dumpfile 'x'
--;
SELECT 1 where 1
--;
SELECT 1 where
--;
SELECT 1 having 1
--;
SELECT 1 having a
--;
SELECT 1 group by 1
--;
SELECT 1 order by 1
--;
SELECT 1 limit 1
--;
SELECT 1 limit 1,2
--;
SELECT 1 limit 1 offset 2
--;
SELECT 1 limit a
--;
SELECT 1 limit 1+1
--;
SELECT 1 limit -1
--;
SELECT 1 limit ?
--;
SELECT 1 limit ?,?
--;
SELECT 1 limit '1'
--;
SELECT 1 limit 1.5
--;
SELECT 1 limit 0x10
--;
SELECT 1 limit @a
--;
SELECT 1 limit 18446744073709551616
--;
SELECT 1 limit all
--;
SELECT 1 for update
--;
SELECT 1 for update for share
--;
SELECT 1 for share
--;
SELECT 1 lock in share mode
--;
SELECT 1 lock in share mode for update
--;
SELECT 1e5a FROM t
--;
SELECT 1.5a FROM t
--;
SELECT 1_000 FROM t
--;
SELECT 0x41g FROM t
--;
SELECT 0b1a FROM t
--;
SELECT 12ab FROM t
--;
SELECT t.1a FROM t
--;
SELECT t.1 FROM t
--;
SELECT /*!800001 1*/ FROM t
--;
SELECT /*!100000 9*/ 1 FROM t
--;
SELECT /*!080413 1*/ FROM t
--;
SELECT /*!80000*/ 1 FROM t
--;
SELECT /*!800000 1*/ FROM t
--;
SELECT /*!090000 9*/ 1 FROM t
--;
SELECT /*!80000 1*/ + 1 FROM t
--;
SELECT /*!08041 1*/ FROM t
--;
SELECT a/*!99999 x */+1 FROM t
--;
SELECT a+1 /* c */ FROM t
--;
SELECT a+1 /* c */ x FROM t
--;
SELECT a+1 /*!99999 c */ FROM t
--;
SELECT /* c */ a+1 FROM t
--;
SELECT a+1 -- c FROM t
--;
SELECT +(a+1) FROM t
--;
SELECT +x'41' FROM t
--;
SELECT +true FROM t
--;
SELECT +null FROM t
--;
SELECT (null) FROM t
--;
SELECT +1.5 FROM t
--;
SELECT (1.50) FROM t
--;
SELECT +now() FROM t
--;
SELECT + - a FROM t
--;
SELECT '   ' FROM t
--;
SELECT ' a b ' FROM t
--;
SELECT interval 1 day + d = 1 FROM t
--;
SELECT interval 1 day + d and 1 FROM t
--;
SELECT interval 1 day + d is null FROM t
--;
SELECT a is true is true FROM t
--;
SELECT a is true is null FROM t
--;
SELECT a is null is true FROM t
--;
SELECT a is true and 1 FROM t
--;
SELECT a or b is true FROM t
--;
SELECT c like 'a' is null FROM t
--;
SELECT a member of (j) = 1 FROM t
--;
SELECT a member (j) FROM t
--;
SELECT 1 member of (concat('[','1]')) FROM t
--;
SELECT 1 member of (1+1) FROM t
--;
SELECT 1+1 member of (j) FROM t
--;
SELECT 'abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz' FROM t
--;
SELECT 1+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111+11111111111 FROM t
--;
SELECT a from t where not (a = 1)
--;
SELECT a from t where not (a = 1 or b = 2)
--;
SELECT a from t where not (a in (1,2))
--;
SELECT a from t where not (a between 1 and 2)
--;
SELECT a from t where not (a is null)
--;
SELECT a from t where not (a < 1)
--;
SELECT a from t where not (a <= 1)
--;
SELECT a from t where not (a <=> 1)
--;
SELECT a from t where not (c like 'x')
--;
SELECT a from t where not (a xor b)
--;
SELECT a from t where not exists (select 1)
--;
SELECT a from t where not (a > any (select 1)) FROM t
--;
SELECT a from t where not (a > all (select 1))
--;
SELECT a from t where not (a = any (select 1)) FROM t
--;
SELECT a from t where a = 1 and a
--;
SELECT a from t where a + 1
--;
SELECT a from t where null
--;
SELECT a from t where true
--;
SELECT a from t where 'x'
--;
SELECT a from t where now()
--;
SELECT a from t where (select 1)
--;
SELECT a from t where if(a,b,1)
--;
SELECT a from t where case when a then b end
--;
SELECT a from t where case when a = 1 then b end
--;
SELECT a from t where ifnull(a,1)
--;
SELECT a from t where coalesce(a,1)
--;
SELECT a from t where a xor b
--;
SELECT a from t where (a,b) = (1,2)
--;
SELECT a from t where (a,b) <> (1,2)
--;
SELECT a from t where (a,b) <=> (1,2)
--;
SELECT a from t where (a,b) in (select 1,2) FROM t
--;
SELECT a from t where a = 1 = 1
--;
SELECT a from t where isnull(a)
--;
SELECT a from t where match (c) against ('x')
--;
SELECT a from t where json_contains(j,'1')
--;
SELECT a from t where json_valid(j)
--;
SELECT a from t where regexp_like(c,'x')
--;
SELECT a from t where a <=> null
--;
SELECT a from t where -a
--;
SELECT a from t where a is true
--;
SELECT a from t where not a is true
--;
SELECT a from t where cast(a as signed)
--;
SELECT a from t where not (a = 1) = 1
--;
SELECT a from t having a
--;
SELECT a from t having not a
--;
SELECT a from t x join t y on x.a
--;
SELECT if(a and b, 1, 2) FROM t
--;
SELECT if(not a, 1, 2) FROM t
--;
SELECT if(a = 1, 1, 2) FROM t
--;
SELECT sum(a = 1) FROM t
--;
SELECT sum(not a) FROM t
--;
SELECT sum(a and b) FROM t
--;
SELECT (a = 1) + (b = 2) FROM t
--;
SELECT not a + not b FROM t
--;
SELECT not (a = 1) FROM t
--;
SELECT !(a = 1) FROM t
--;
SELECT not (a and b) FROM t
--;
SELECT a = (b and 1) FROM t
--;
SELECT a in (1,'x',null) FROM t
--;
SELECT a in (b,1) FROM t
--;
SELECT (a) in ((1)) FROM t
--;
SELECT (a,b) not in ((1,2)) FROM t
--;
SELECT (a,b) in ((1,2)) FROM t
--;
SELECT a not in (null) FROM t
--;
SELECT 1 union select 2 union select 3
--;
SELECT 1 union all select 2 union all select 3
--;
SELECT 1 union all select 2 union select 3
--;
SELECT 1 union select 2 union all select 3 union all select 4
--;
SELECT 1 union select 2 union all select 3 union select 4
--;
SELECT 1 except select 2 except select 3
--;
SELECT 1 except select 2 union select 3
--;
SELECT 1 union select 2 except select 3
--;
SELECT 1 intersect select 2 intersect select 3
--;
SELECT 1 intersect select 2 union select 3
--;
SELECT 1 union all select 2 except all select 3
--;
SELECT 1 union (select 2 except select 3) FROM t
--;
SELECT 1 union (select 2 limit 1) FROM t
--;
SELECT 1 union (select 2 order by 1) FROM t
--;
SELECT 1 union select 2 order by 1 limit 1
--;
SELECT 1 union values row(2)
--;
SELECT 1 union values row(2), row(3) order by 1
--;
SELECT 1 union table t
--;
SELECT a from (select 1 as a union select 2) x FROM t
--;
SELECT a from ((select 1 as a) union (select 2)) x FROM t
--;
SELECT a from ((select 1 as a) x) FROM t
--;
SELECT a from ((select 1 as a) x join t y) FROM t
--;
SELECT a from ((select 1 as a) limit 1) x FROM t
--;
SELECT a from (((select 1 as a))) x FROM t
--;
SELECT a from (((t)))
--;
SELECT a from ((t join t y))
--;
SELECT a from (t, t y) join t z
--;
SELECT t.a from t join t y join t z on 1 on 1
--;
SELECT t.a from t left join t y join t z on 1
--;
SELECT t.a from t left join t y join t z on 1 on 1
--;
SELECT t.a from t left join t y
--;
SELECT t.a from t natural join t y natural join t z
--;
SELECT t.a from t join t y natural join t z on 1
--;
SELECT t.a from t natural join t y on 1
--;
SELECT t.a from t inner cross join t y
--;
SELECT t.a from t natural inner join t y
--;
SELECT t.a from t natural straight_join t y
--;
SELECT t.a from t cross join t y on 1
--;
SELECT t.a from t left join t y join t z using (a) on 1
--;
SELECT t.a from t join t y on 1 on 1
--;
SELECT t.a from t full join t y
--;
SELECT t.a from t full join t y on 1
--;
SELECT t.a from t left join (t y) on 1
--;
SELECT a from (select 1 as a) FROM t
--;
SELECT a from (values row(1,2)) x
--;
SELECT a from (values row(1,2)) x (a, b)
--;
SELECT a from (table t) x
--;
SELECT a from t x (a)
--;
SELECT a from lateral (select 1 as a) x FROM t
--;
SELECT t.a from t left join lateral (select 1 as q) x on 1
--;
SELECT t.a from t left join lateral (select 1 as q) x
--;
SELECT a from t as 'x'
--;
SELECT a from t `x y`
--;
SELECT a from ask . t
--;
SELECT a from ask.t.x
--;
SELECT a from .t
--;
SELECT a from t use index (ib) use index (ib)
--;
SELECT a from t use index (ib) force index (ib)
--;
SELECT a from t use key (ib,)
--;
SELECT a from t use index ib
--;
SELECT a from t use index for join (ib) x
--;
SELECT a from t x use index (primary)
--;
SELECT a from t force index ()
--;
SELECT a from t partition (p0) x
--;
SELECT a from t x partition (p0)
--;
SELECT a from { x t }
--;
SELECT a from { oj t }
--;
SELECT a from { oj t, t y }
--;
SELECT a from t group by a asc
--;
SELECT a from t group by a desc
--;
SELECT a from t group by (a)
--;
SELECT a from t group by a with rollup order by a
--;
SELECT a from t group by rollup(a)
--;
SELECT a from t group by rollup(a,b)
--;
SELECT a from t group by grouping sets (a)
--;
SELECT a from t group by rollup (a) having 1
--;
SELECT grouping(a) from t group by a with rollup
--;
SELECT a from t order by a with rollup
--;
SELECT a from t order by a asc desc
--;
SELECT a from t order by a nulls last
--;
SELECT a from t order by (select 1)
--;
SELECT a from t order by a, limit 1
--;
SELECT a from t limit 1 order by a
--;
SELECT a from t where 1 where 1
--;
SELECT a from t having 1 group by a
--;
SELECT a from t for update of t
--;
SELECT a from t for update of t nowait
--;
SELECT a from t for update skip locked
--;
SELECT a from t for share of t, y
--;
SELECT a from t for update of ask.t
--;
SELECT a from t lock in share mode nowait
--;
SELECT a from t for update limit 1
--;
SELECT a from t limit 1 for update
--;
SELECT a from t into @a
--;
SELECT a into @a from t
--;
SELECT a into @a from t into @b
--;
SELECT a from t into @a for update
--;
SELECT a from t for update into @a
--;
SELECT a from t where 1 into @a limit 1
--;
SELECT a from t limit 1 into @a
--;
SELECT a from t into outfile 'x' fields terminated by ',' lines terminated by '\n'
--;
SELECT a from t into outfile 'x' character set utf8mb4 columns terminated by ',' optionally enclosed by '"' escaped by '' lines starting by 'x' terminated by 'y'
--;
SELECT a from t into outfile 'x' lines terminated by 'x' fields terminated by ','
--;
SELECT a from t into outfile 'x' fields
--;
SELECT a from t into dumpfile 'x', 'y'
--;
SELECT a from t window w as (order by a)
--;
SELECT a from t window w as (order by a), w as (order by b)
--;
SELECT a from t window w as ()  order by a
--;
SELECT a from t order by a window w as ()
--;
SELECT a from t having 1 window w as (partition by a)
--;
SELECT sum(a) over (w order by b rows 1 preceding) from t window w as (partition by a)
--;
SELECT a from t qualify 1
--;
SELECT a from t qualify row_number() over () = 1
--;
SELECT a from t tablesample bernoulli (10)
--;
SELECT a from t x tablesample system (10)
--;
SELECT a from t tablesample system (10) x
--;
SELECT a from t tablesample system 10
--;
SELECT /*+ qb_name(x) */ a from t
--;
SELECT /*+ set_var(sql_mode='') */ a from t
--;
SELECT /*+ set_var(sort_buffer_size=1000) set_var(sort_buffer_size=2000) */ a from t
--;
SELECT /*+ nonsense */ a from t
--;
SELECT /*+ */ a from t
--;
SELECT distinct /*+ x */ a from t
--;
SELECT /*+ index(t ib) */ a from t
--;
SELECT /*+ index(t@qb1 ib) join_order(t) semijoin(materialization) */ a from t
--;
SELECT /*+ bka(t),,, */ a from t
--;
SELECT /*+ max_execution_time(abc) */ a from t
--;
SELECT /*+ join_index(t ib) */ a from t
--;
SELECT /*+ no_merge(t) */ a from t
--;
select 1
--;
select a from t
--;
select * from t
--;
select t.* from t
--;
select a, b as x from t as q
--;
select a from t where a = 1
--;
select a from t where 1
--;
select 1 from dual
--;
select 1 from dual where 1
--;
select distinct a from t
--;
select all a from t
--;
select straight_join a from t
--;
select sql_calc_found_rows a from t
--;
select sql_no_cache a from t
--;
select sql_small_result sql_big_result sql_buffer_result high_priority a from t
--;
select a, count(*) from t group by a
--;
select a, count(*) from t group by a with rollup
--;
select a, count(*) from t group by a, b having count(*) > 1
--;
select a from t order by a
--;
select a from t order by a desc, b asc
--;
select a from t order by 1
--;
select a as z from t order by z
--;
select a from t limit 1
--;
select a from t limit 1, 2
--;
select a from t limit 2 offset 1
--;
select a from t for update
--;
select a from t for share
--;
select a from t lock in share mode
--;
select a from t union select b from t
--;
select a from t union all select b from t
--;
select a from t union distinct select b from t order by 1 limit 3
--;
(select a from t limit 1) union (select b from t)
--;
(select a from t) union (select b from t)
--;
select 1 except select 2
--;
select 1 intersect select 2
--;
select 1 intersect all select 2
--;
select 1 union select 2 intersect select 3
--;
(select 1 union select 2) intersect select 3
--;
select 1 union (select 2 union all select 3)
--;
select 1 union select 2 union all select 3
--;
(select 1 union select 2 order by 1 limit 1) union select 3
--;
((select 1))
--;
(select 1 limit 1)
--;
(select 1) limit 1
--;
(select 1 limit 5) limit 1
--;
values row(1,2),row(3,4)
--;
values row(1,2) order by column_0 limit 1
--;
table t
--;
table t order by a limit 1
--;
select 1 union table t2
--;
select x.a from t x join t y on x.a = y.a
--;
select x.a from t x inner join t y
--;
select x.a from t x cross join t y
--;
select x.a from t x, t y
--;
select x.a from t x, t y, t z where x.a = y.a
--;
select x.a from t x left join t y on x.a = y.a
--;
select x.a from t x left outer join t y on x.a = y.a
--;
select x.a from t x right join t y on x.a = y.a
--;
select x.a from t x left join t y using (a)
--;
select x.a from t x join t y using (a,b)
--;
select x.a from t x natural join t y
--;
select x.a from t x natural left join t y
--;
select x.a from t x straight_join t y
--;
select x.a from t x straight_join t y on x.a = y.a
--;
select x.a from t x join t y join t z on x.a = z.a
--;
select x.a from t x join t y on 1 join t z on x.a = z.a
--;
select x.a from t x join (t y join t z on y.a = z.a) on x.a = y.a
--;
select x.a from t x left join (t y, t z) on x.a = y.a
--;
select x.a from (t x, t y)
--;
select x.a from t x, t y join t z on y.a = z.a
--;
select x.a from t x left join t y left join t z on y.a = z.a on x.a = y.a
--;
select x.a from (select a from t) x
--;
select x.a from (select a from t) as x
--;
select x.q from (select a from t) x (q)
--;
select x.a from t y, lateral (select y.a) x
--;
select x.a from t use index (ib)
--;
select a from t use index (ib)
--;
select a from t use index ()
--;
select a from t force index for join (ib)
--;
select a from t ignore key for order by (primary, ib)
--;
select a from t use index for group by (ib) ignore index (fc)
--;
select a from t partition (p0)
--;
with c as (select 1 as x) select x from c
--;
with recursive c (n) as (select 1 union all select n + 1 from c where n < 5) select n from c
--;
with c as (select 1 as x), d as (select x from c) select d.x from d
--;
select jt.x from json_table('[1]', '$[*]' columns (x int path '$')) jt
--;
select jt.x from json_table('[1]', '$[*]' columns (o for ordinality, x int path '$' default '1' on empty null on error, e int exists path '$.a', nested path '$.b[*]' columns (z varchar(10) path '$' error on empty error on error))) as jt
--;
select a, sum(a) over w from t window w as (partition by b order by a)
--;
select a, sum(a) over (w order by a) from t window w as (partition by b), w2 as (w)
--;
select a from t where a in (select b from t where b > 1 order by b)
--;
select a from t where exists (select 1 from t q where q.a = t.a)
--;
select (select max(a) from t) as m
--;
select a from ask.t
--;
select ask.t.a from ask.t
--;
select /*+ max_execution_time(1000) */ a from t
--;
select /*+ no_index(t ib) bka(t) */ a from t
--;
select a from t where a = 1 and b = 2 and c = 'x'
--;
select a from t where a = 1 or (b = 2 or c = 'x')
--;
select a from t where (a = 1 and b = 2) or c = 'x'
--;
select a from t where not (a = 1 and b = 2)
--;
select 'x' as `a``b`
--;
select 1, 1, 1
--;
select a, a from t
--;
select a+1, a+1 from t
--;
select null
--;
select 'x', "y"
--;
select '\'', 'a\\b', 'a\nb', 'a\0b', 'a%b', 'é'
--;
select _latin1'é' as x
--;
select a from { oj t left outer join (select 1 as q) z on 1 }
--;
select a from t group by a order by null
--;
select a from t group by a+1
--;
select a+1 as q from t group by q
--;
select a from t having a > 1
--;
select count(*) from t having count(*) > 1 order by 1
--;
select 1 into @a
--;
select a from t tablesample system (10)
--;
select a from t where a member of ('[1]')
--;
select a from t where a -> '$.x'
--;
select x.* , 1 from t x
--;
select sum(a) as s from t group by b with rollup having s > 1 order by s desc limit 5
--;
select a from t where date_add(d, interval 1 day) > now() group by a
--;
SELECT INTERVAL 1 DAY + d - INTERVAL 1 DAY COLLATE utf8mb4_bin FROM t
--;
SELECT d + INTERVAL 1 DAY ^ 2 FROM t
--;
SELECT INTERVAL 1 DAY + d IS TRUE IS TRUE FROM t
--;
SELECT INTERVAL 1 HOUR + b REGEXP 'x' NOT IN (1, 2) FROM t
--;
SELECT a FROM t WHERE a = 1 AND (b = 2 OR NOT EXISTS (SELECT 1))
--;
SELECT if(NOT EXISTS (SELECT 1), 1, 2) FROM t
--;
SELECT a FROM t WHERE a = 1 AND EXISTS (SELECT 1) IS NOT TRUE
--;
SELECT a FROM t WHERE NOT (a = 1 AND EXISTS (SELECT 1))
--;
SELECT a FROM t WHERE (a, b) = (1, 2) AND c
--;
SELECT a FROM t WHERE a = 1 AND b IN (SELECT 1)
--;
--mode PIPES_AS_CONCAT
SELECT -1 || 2 FROM t
--;
SELECT !a || b FROM t
--;
SELECT a || b ^ 2 FROM t
--;
SELECT 2 ^ a || b FROM t
--;
SELECT a || b || c FROM t
--;
SELECT a || b COLLATE utf8mb4_bin FROM t
--;
SELECT a || b LIKE 'x' || 'y' FROM t
--;
SELECT a * b || c FROM t
--;
SELECT BINARY a || b FROM t
--;
SELECT a FROM t WHERE a || b OR c
--;
--mode HIGH_NOT_PRECEDENCE
SELECT NOT a BETWEEN 1 AND 2 FROM t
--;
SELECT NOT a = b FROM t
--;
SELECT NOT a + 1 FROM t
--;
SELECT a = NOT b FROM t
--;
SELECT NOT a IS NULL FROM t
--;
SELECT NOT NOT a FROM t
--;
--mode ANSI_QUOTES
SELECT "a", 'x' "y z" FROM "t"
