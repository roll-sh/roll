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
    open(f"{out}/gen-{name}.txt", "w").write("\n".join(cases) + "\n")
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
