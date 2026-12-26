#!/usr/bin/env python3
"""Writes the generated cases of tests/cases (gen-*.txt): cases.py <directory>. Then tools/record.py."""
import itertools, random, sys

out = sys.argv[1]
rnd = random.Random(7)

INTS = ["0", "1", "-1", "7", "127", "-128", "255", "2147483648", "9223372036854775807", "-9223372036854775808", "18446744073709551615"]
DECS = ["0.0", "1.5", "-2.5", "0.005", "123456.789", "99999999999999999999.99", "-0.000001", "1.10"]
REALS = ["0e0", "1.5e0", "-2.5e0", "1e10", "1e-7", "1.7976931348623157e308", "3.3333333333333335e0"]
TEXTS = ["''", "'abc'", "'12'", "' 12 '", "'12abc'", "'1.9'", "'-3e2'", "'ABC'", "'é'", "'2024-02-29'", "'10:11:12'"]
DATES = ["date'2024-02-29'", "date'1999-12-31'", "timestamp'2024-02-29 13:14:15'", "timestamp'2023-01-01 00:00:00.123456'", "time'-12:34:56'", "time'838:59:59'", "time'01:02:03.5'"]
JSONS = ["cast('1' as json)", "cast('\"a\"' as json)", "cast('[1,2]' as json)", "cast('{\"a\":1}' as json)", "cast('null' as json)", "cast('true' as json)"]
BITS = ["x'41'", "b'101'", "cast('ab' as binary)", "cast(200 as unsigned)", "cast(-7 as signed)", "cast(0.1 as float)"]
ALL = INTS + DECS + REALS + TEXTS + DATES + JSONS + BITS + ["null", "true"]
NUMS = INTS + DECS + REALS

def write(name, cases, most=None):
    cases = list(dict.fromkeys(cases))
    if most and len(cases) > most:
        cases = sorted(rnd.sample(cases, most))
    open(f"{out}/gen-{name}.txt", "w", encoding="utf-8").write("\n".join(cases) + "\n")
    print(name, len(cases))

pairs = lambda a, b: itertools.product(a, b)
write("arith", [f"{a} {o} {b}" for (a, b), o in itertools.product(pairs(ALL, ALL), ["+", "-", "*", "/", "div", "%"])], 1500)
write("compare", [f"{a} {o} {b}" for (a, b), o in itertools.product(pairs(ALL, ALL), ["=", "<", ">=", "<=>"])], 1200)
types = ["signed", "unsigned", "decimal(10,2)", "decimal(65,30)", "double", "float", "char", "char(2)", "binary(4)", "date", "datetime", "datetime(3)", "time", "time(2)", "json", "year"]
write("cast", [f"cast({a} as {t})" for a, t in pairs(ALL, types)])
write("bits", [f"{a} {o} {b}" for (a, b), o in itertools.product(pairs(ALL, ["1", "3", "'2'", "1.5", "null", "x'0F'", "64"]), ["&", "|", "^", "<<", ">>"])], 500)
one = ["abs", "ceil", "floor", "round", "sign", "sqrt", "exp", "ln", "log2", "log10", "hex", "bin", "oct", "length", "char_length", "upper", "reverse", "ascii", "ord", "quote",
       "bit_count", "crc32", "md5", "to_base64", "json_quote", "json_type", "json_valid", "json_depth", "json_length", "is_uuid", "inet_ntoa", "charset", "collation", "coercibility", "-", "~", "not ", "sec_to_time", "from_days"]
write("one", [f"{f}({a})" for f, a in pairs(one, ALL)], 1300)
write("round", [f"{f}({a}, {n})" for f, a, n in itertools.product(["round", "truncate", "format"], NUMS + ["'12.345'", "null"], ["0", "2", "-1", "-3", "30", "null"])], 400)
temporal = DATES + ["'2024-02-29 01:02:03.45'", "'2024-1-2'", "20240229", "20240229131415.5", "'0000-00-00'", "'2024-00-10'", "'2023-02-30'", "'garbage'", "'11:12'", "null", "0", "101112"]
dates = ["year", "month", "day", "quarter", "hour", "minute", "second", "microsecond", "dayofweek", "weekday", "dayofyear", "weekofyear", "week", "yearweek", "dayname", "monthname", "last_day",
         "to_days", "to_seconds", "time_to_sec", "unix_timestamp", "date", "time", "timestamp"]
write("dates", [f"{f}({a})" for f, a in pairs(dates, temporal)])
units = ["microsecond", "second", "minute", "hour", "day", "week", "month", "quarter", "year", "minute_second", "hour_microsecond", "day_hour", "day_second", "year_month"]
write("interval", [f"{a} {s} interval {n} {u}" for a, s, n, u in itertools.product(temporal, "+-", ["1", "-1", "'1:30'", "1.5", "40", "'x'", "null", "100000"], units)], 700)
write("extract", [f"extract({u} from {a})" for u, a in pairs(units, temporal)], 250)
write("diff", [f"timestampdiff({u}, {a}, {b})" for u, a, b in itertools.product(units[:9], temporal[:12], temporal[:12])] +
      [f"{f}({a}, {b})" for f, a, b in itertools.product(["datediff", "timediff", "addtime", "subtime", "timestamp"], temporal, temporal)], 700)
fmts = "a b c D d e f H h I i j k l M m p r S s T U u V v W w X x Y y %".split()
write("format", [f"date_format('{d}', '%{f}')" for d, f in pairs(["2024-02-29 13:04:05.678", "2023-01-01", "2008-12-31 00:00:00", "2024-00-00"], fmts)] +
      [f"time_format('{d}', '%{f}')" for d, f in pairs(["13:04:05.678", "-100:00:01"], fmts)] +
      [f"week('{d}', {m})" for d, m in pairs(["2024-01-01", "2023-01-01", "2020-12-31", "2005-01-02", "1987-01-01"], range(8))])
strs = ["'héllo wörld'", "'aXbXc'", "''", "_latin1 x'E961'", "x'00FF'", "12345", "null", "'日本語'"]
nums = ["0", "1", "2", "-2", "100", "null", "1.5", "'3'"]
write("strings", [f"{f}({s}, {n})" for f, s, n in itertools.product(["left", "right", "substring", "repeat"], strs, nums)] +
      [f"substring({s}, {a}, {b})" for s, a, b in itertools.product(strs, nums, nums)] +
      [f"{f}({s}, {n}, {p})" for f, s, n, p in itertools.product(["lpad", "rpad"], strs, nums, ["'xy'", "''", "'é'"])] +
      [f"{f}({s}, {d}, {n})" for f, s, d, n in itertools.product(["substring_index"], strs, ["'X'", "'l'", "''"], nums)] +
      [f"insert({s}, {a}, {b}, 'zz')" for s, a, b in itertools.product(strs, nums, nums)], 800)
mix = strs + ["'l'", "'X' collate utf8mb4_bin", "'É'", "_latin1'x' collate latin1_bin"]
write("search", [f"{f}({a}, {b})" for f, a, b in itertools.product(["locate", "instr", "strcmp", "find_in_set", "concat", "nullif", "ifnull", "coalesce"], mix, mix)] +
      [f"{a} like {b}" for a, b in pairs(mix, ["'h%'", "'%X%'", "'_é%'", "'%L_'", "''", "null"])])
some = ["1", "2.50", "1e0", "'10'", "'b'", "date'2024-02-29'", "time'10:00:00'", "null", "18446744073709551615", "cast('[1]' as json)"]
write("choose", [f"{f}({a}, {b}, {c})" for f, a, b, c in itertools.product(["if", "greatest", "least", "coalesce", "field", "interval", "concat_ws"], some, some, some)], 700)

columns = ["tinyint", "tinyint unsigned", "int", "bigint unsigned", "decimal(5,2)", "decimal(5,2) unsigned", "float", "double", "double(5,2)", "bit(4)", "year", "date", "datetime", "datetime(3)", "timestamp",
           "time", "time(1)", "char(3)", "varchar(3)", "binary(3)", "varbinary(3)", "tinytext", "varchar(3) character set latin1", "enum('a','b','3')", "set('a','b','c')", "json"]
values = ["0", "1", "-1", "300", "18446744073709551615", "1.005", "-1234.5678", "999.995", "1.5e0", "2.5e0", "1e40", "''", "'abc'", "'abc  '", "'abcd'", "'12'", "'12x'", "' 7 '", "'1.6'", "'a,c'", "'a,x'", "'B'", "'3'",
          "'日本'", "x'FF41'", "x'41'", "'2024-02-29'", "'2023-02-30'", "'2024-02-29 23:59:59.9999'", "'0000-00-00'", "'2024-00-10'", "'1969-12-31'", "20240229", "101112", "'10:11:12.55'", "'900:00:00'", "'garbage'",
          "timestamp'2024-02-29 13:14:15.5'", "time'10:11:12'", "'{\"a\": 1}'", "'{a}'", "cast('[1]' as json)", "cast('5' as json)", "true", "'99'", "'5'", "2155", "70"]
write("store", [f"{m}{c} <- {v}" for m, c, v in itertools.product(["", "loose "], columns, values)], 1800)
aggregates = ["count(c)", "sum(c)", "avg(c)", "min(c)", "max(c)", "bit_and(c)", "bit_or(c)", "bit_xor(c)", "std(c)", "stddev_samp(c)", "var_pop(c)", "var_samp(c)", "group_concat(c)", "json_arrayagg(c)", "json_objectagg(c,c)"]
lists = [("signed", "1 | 2 | 2 | null | -5"), ("unsigned", "18446744073709551615 | 1"), ("decimal(10,3)", "1.5 | 2.25 | 3.001"), ("double", "1.5 | 2.5 | 1e10"), ("char", "'b' | 'A' | 'é' | null"), ("char", "'1' | '2x'"),
         ("date", "'2024-02-29' | '2023-01-01'"), ("time", "'10:00:00' | '-01:00:00'"), ("datetime(2)", "'2024-02-29 01:02:03.45'"), ("json", "'[1]' | '2' | '\"x\"'"), ("signed", "null | null"), ("binary(2)", "'ab' | 'cd'"), ("signed", "7")]
write("aggregate", [f"{a} {t} <- {v}" for a, (t, v) in pairs(aggregates, lists)])
collations = ["utf8mb4_0900_ai_ci", "utf8mb4_0900_as_ci", "utf8mb4_0900_as_cs", "utf8mb4_0900_bin", "utf8mb4_bin", "utf8mb4_general_ci", "utf8mb4_unicode_ci", "utf8mb4_unicode_520_ci"]
letters = ["a", "A", "á", "ä", "b", "ß", "s", "ss", "S", " ", "  ", "-", "1", "é", "e", "É", "ñ", "n", "ø", "o", "ł", "l", "ı", "i", "İ", "я", "Я", "ё", "е", "ﬁ", "f", "中", "国", "가", "각", "😀", "🍣", "😁", "\u0301", "ا", "أ", "क", "Σ", "ς", "σ", "ｱ", "ア", "あ"]
word = lambda: "".join(rnd.choice(letters) for _ in range(rnd.randint(0, 3)))
write("collate", [f"strcmp('{a}' collate {c}, '{b}')" for c in collations for a, b in ((word(), word()) for _ in range(130))] + [f"weight_string('{word()}' collate {c})" for c in collations for _ in range(25)] +
      [f"'{a}' like '{b}%' collate {c}" for c in collations for a, b in ((word(), word()) for _ in range(12))])
bytes_ = ["latin1_swedish_ci", "latin1_general_cs", "latin1_german1_ci", "cp1251_general_ci", "cp1250_general_ci", "latin2_general_ci", "greek_general_ci", "koi8r_general_ci", "cp1256_general_ci", "ascii_general_ci"]
write("bytes", [f"{f}(convert('{w}' using {c.split('_')[0]}) collate {c})" for c in bytes_ for f in ["upper", "lower", "hex", "weight_string", "char_length"] for w in ["aÉß ", "яЖ", "Ωσ", "łŐ", "€a", "ا"]])

# Expressions in expressions: what a function makes of another's result and its type.
NUM = [lambda d: f"({gen(d)} {rnd.choice('+-*/%')} {gen(d)})", lambda d: f"{rnd.choice(['abs', 'floor', 'ceil', 'round', 'sign', 'length', 'char_length', 'crc32', 'bit_count'])}({gen(d)})",
       lambda d: f"round({gen(d)}, {rnd.randint(-2, 4)})", lambda d: f"truncate({gen(d)}, {rnd.randint(-2, 4)})", lambda d: f"cast({gen(d)} as {rnd.choice(['signed', 'decimal(12,3)', 'double'])})", lambda d: f"({gen(d)} {rnd.choice(['=', '<', '>=', '<=>', 'and', 'or'])} {gen(d)})"]
STR = [lambda d: f"concat({gen(d)}, {gen(d)})", lambda d: f"{rnd.choice(['left', 'right', 'substring', 'repeat'])}({gen(d)}, {rnd.randint(0, 5)})", lambda d: f"{rnd.choice(['upper', 'reverse', 'trim', 'hex', 'lower'])}({gen(d)})",
       lambda d: f"lpad({gen(d)}, {rnd.randint(1, 12)}, '*')", lambda d: f"cast({gen(d)} as char)", lambda d: f"replace({gen(d)}, {gen(d)}, 'x')", lambda d: f"concat_ws('-', {gen(d)}, {gen(d)})"]
ANY = [lambda d: f"if({gen(d)}, {gen(d)}, {gen(d)})", lambda d: f"coalesce({gen(d)}, {gen(d)})", lambda d: f"ifnull({gen(d)}, {gen(d)})", lambda d: f"case when {gen(d)} then {gen(d)} else {gen(d)} end", lambda d: f"greatest({gen(d)}, {gen(d)})", lambda d: f"nullif({gen(d)}, {gen(d)})"]
DAY = [lambda d: f"(date'2024-02-29' + interval {rnd.randint(-40, 40)} {rnd.choice(['day', 'month', 'hour'])})", lambda d: f"cast({rnd.choice(TEXTS + DATES[:4])} as date)", lambda d: f"makedate(2024, {rnd.randint(1, 366)})", lambda d: f"sec_to_time({gen(d)})"]
LEAF = ["0", "1", "2.50", "-3", "7e0", "1.25", "'abc'", "'12'", "'é'", "null", "true", "10", "0.1", "date'2024-01-31'", "time'10:20:30'", "'2024-02-29'"]
def gen(d):
    if d <= 0 or rnd.random() < 0.2:
        return rnd.choice(LEAF)
    return rnd.choice(rnd.choice([NUM, NUM, STR, STR, ANY, DAY]))(d - 1)
write("nested", [gen(3) for _ in range(6000)], 2500)

# Over columns: a constant beside one is read as its type, and texts name it.
held = [("int", "5"), ("int unsigned", "7"), ("bigint", "9007199254740993"), ("decimal(10,2)", "1.50"), ("float", "0.1"), ("double", "2.5"), ("double(8,3)", "1.5"), ("bit(4)", "5"), ("year", "2024"), ("date", "'2024-02-29'"),
        ("datetime", "'2024-02-29 13:14:15'"), ("datetime(2)", "'2024-02-29 13:14:15.25'"), ("timestamp", "'2024-02-29 13:14:15'"), ("time", "'10:00:00'"), ("char(5)", "'abc'"), ("varchar(20)", "'10:00'"), ("varchar(20)", "'2024-02-29'"),
        ("varchar(20) character set latin1", "x'E961'"), ("varbinary(5)", "'ab'"), ("binary(4)", "'ab'"), ("text", "'12 apples'"), ("enum('b','a')", "'a'"), ("set('x','y')", "'x,y'"), ("json", "'{\"a\": [1, 2]}'"), ("int", "null"), ("varchar(9)", "null")]
beside = ["0", "5", "1.5", "0.1", "'5'", "'10:00'", "'abc'", "'ABC'", "'2024-02-29'", "'2024-02-29 13:14:15'", "20240229", "240229", "100000", "null", "'b'", "2", "9007199254740992", "'9007199254740993'", "true", "'x,y'", "date'2024-02-29'", "time'10:00:00'"]
alone = ["c + 0", "c * 1.5", "-c", "not c", "concat(c, '!')", "hex(c)", "length(c)", "upper(c)", "if(c, 1, 2)", "round(c, 1)", "abs(c)", "floor(c)", "cast(c as signed)", "cast(c as char)", "cast(c as decimal(8,1))", "cast(c as date)", "cast(c as time)", "cast(c as json)",
         "c is null", "c like '%1%'", "year(c)", "hour(c)", "date_format(c, '%Y %H')", "extract(day_hour from c)", "c + interval 1 day", "unix_timestamp(c)", "to_days(c)", "charset(c)", "collation(c)", "coercibility(c)", "json_extract(c, '$.a')", "json_type(c)", "c div 2", "c % 2", "c / 3",
         "c & 3", "c | 8", "~c", "bin(c)", "md5(c)", "quote(c)", "c regexp 'a'", "coalesce(c, 'z')", "coalesce(c, 1)", "ifnull(c, 1.25)", "nullif(c, 5)", "greatest(c, 3)", "least(c, 'm')", "left(c, 3)", "reverse(c)", "lpad(c, 12, '*')", "replace(c, 'a', 'b')", "convert(c using latin1)", "weight_string(c)", "sec_to_time(c)", "timestampdiff(day, c, '2024-03-01')", "concat(c, c)"]
write("column", [f"{e} @ {t} <- {v}" for e, (t, v) in pairs(alone, held)] + [f"c {o} {b} @ {t} <- {v}" for o, b, (t, v) in itertools.product(["=", "<", ">=", "<=>"], beside, held)] +
      [f"{e} @ {t} <- {v}" for e, (t, v) in pairs([f"c in ({a}, {b})" for a, b in zip(beside, beside[3:])] + [f"c between {a} and {b}" for a, b in zip(beside, beside[5:])], held)], 3000)

# Named time zones: moments that don't exist or exist twice, before the zones and long after.
zones = ["Europe/Budapest", "Europe/London", "America/New_York", "America/Sao_Paulo", "Asia/Kolkata", "Asia/Tokyo", "Australia/Lord_Howe", "Africa/Casablanca", "Pacific/Apia", "America/St_Johns", "Asia/Tehran", "UTC"]
moments = ["2024-03-31 02:30:00", "2024-03-31 01:59:59", "2024-03-31 03:00:00", "2024-10-27 02:30:00", "2024-10-27 03:00:00", "2024-03-10 02:30:00", "2024-11-03 01:30:00", "2024-11-03 01:59:59.5", "2024-07-01 12:00:00", "2024-01-01 00:00:00",
           "2011-12-30 12:00:00", "2024-04-07 01:45:00", "2024-10-06 02:15:00", "1970-01-01 00:00:00", "1969-12-31 23:59:59", "1985-06-15 08:00:00", "2037-12-31 23:59:59", "2038-07-01 00:00:00", "2100-07-01 12:00:00", "2999-07-01 12:00:00", "3001-06-01 00:00:00", "2021-02-21 00:30:00"]
write("zones", [f"convert_tz('{m}', '{z}', '{o}')" for m, z, o in itertools.product(moments, zones, ["UTC", "+05:30", "America/New_York"])] +
      [f"in {z}: {e}" for z in zones for m in moments for e in (f"unix_timestamp('{m}')", f"c @ timestamp(1) <- '{m}'")] +
      [f"in {z}: from_unixtime({n})" for z in zones for n in (0, 1711846800, 1711850400, 1730001600, 1730005200, 1709999999, 1710054000, 1710057600, 1730611800, 1730615400, 1325203200, 2147483647, 4118040000, 1712416500, 1712418300)], 1200)
