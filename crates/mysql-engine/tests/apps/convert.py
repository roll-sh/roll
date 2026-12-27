#!/usr/bin/env python3
"""mysql.general_log -> one compat script for each application: convert.py PORT OUT_DIR name ... (run.sh)."""
import json, os, re, sys, pymysql, collections
out, apps = sys.argv[2], sys.argv[3:]
c = pymysql.connect(host="127.0.0.1", port=int(sys.argv[1]), user="root", charset="utf8mb4").cursor()
c.execute("SELECT user_host, thread_id, command_type, argument FROM mysql.general_log")
os.makedirs(out, exist_ok=True)
text = lambda v: v if isinstance(v, str) else v.decode("utf8", "surrogateescape")
rows = [(text(w), t, k, text(a).strip()) for w, t, k, a in c.fetchall()]
def shape(q):
    q = re.sub(r"'(?:[^'\\]|\\.|'')*'|\"(?:[^\"\\]|\\.)*\"|\b\d+(\.\d+)?\b", "?", q)
    return re.sub(r"\?(\s*,\s*\?)+", "?", q)
def short(m):
    """Applications' long texts are bulk and their authors': what matters here is the statement around them."""
    v = m[0]
    if "<!-- wp:" in v: return "'<p>Some words.</p>'"
    if len(v) <= 160: return v
    try: json.loads(re.sub(r"\\(.)", r"\1", v[1:-1])); return v
    except ValueError: return f"'long text of {len(v)}'"
for a in apps:
    names, lines, seen, skipped = {}, [f"CREATE DATABASE `{a}`"], collections.Counter(), 0
    for who, thread, kind, arg in rows:
        if not re.match(rf"(\w*)\[{re.escape(a)}\] @", who): continue
        s = names.setdefault(thread, f"s{len(names) + 1}")
        if kind == "Connect":
            m = re.match(r"\S+ on (\S*) using", arg)
            if m and m[1]: lines.append(f"{s}: USE `{m[1]}`")
        elif kind == "Init DB": lines.append(f"{s}: USE `{arg}`")
        elif kind == "Quit": lines.append(f"{s} leaves")
        elif kind in ("Query", "Execute") and arg:
            # (What HELP answers is MySQL's manual.)
            if re.match(r"(?i)help\b", arg): skipped += 1; continue
            if re.match(r"(?i)\(*\s*(select|show|desc|explain|with|set (names|session|sql|character|@@|autocommit|time))\b", arg) and not re.search(r"(?i)last_insert_id|for update|for share|get_lock|release_lock|found_rows", arg):
                k = shape(arg) if arg[:3].lower() != "set" else s + arg
                seen[k] += 1
                if seen[k] > 2: skipped += 1; continue
            if re.search(r"(?i)sleep\(|\bprocesslist\b|show (engine|(global |session )?(status|variables)$)|\brand\(\)", arg): skipped += 1; continue
            hint = ""
            if re.search(r"(?i)show table status|show (triggers|events|(procedure|function) status)|information_schema.?\.?`?(tables|triggers|routines|events|partitions)|files", arg):
                hint = "-- volatile: create_time update_time created last_altered modified definer data_free table_rows starts\n"
            if re.search(r"(?is)constraint_type.*order by\s+kc\.`?ordinal_position", arg): hint += "-- unordered\n"
            if re.search(r"(?i)now\(|current_timestamp|sysdate|unix_timestamp\(\)|uuid\(|connection_id|curdate|utc_", arg) and not re.match(r"(?i)(create|alter|insert|update)", arg): skipped += 1; continue
            # What is true on one machine only, or of another application's database.
            others = "|".join(x for x in apps if x != a) or "-"
            if re.match(r"(?i)load data|show (/\*!\d+ global \*/ |global |session )?(status|variables)$", arg) or re.search(rf"from `({others})`\.", arg): skipped += 1; continue
            if "authentication_string" in arg: hint += "-- volatile: password_last_changed\n"
            if re.match(r"(?i)select @@socket", arg): hint += "-- volatile: @@socket\n"
            if re.search(r"(?i)information_schema.?\.`?statistics", arg): hint += "-- volatile: cardinality\n" + ("-- unordered\n" if re.search(r"(?i)order by a\.non_unique", arg) else "")
            if re.match(r"(?i)show create trigger", arg): hint += "-- volatile: created\n"
            arg = re.sub(r"'(?:[^'\\]|\\.|'')*'", short, arg, flags=re.S)
            delimited = re.match(r"(?is)create\s.*\b(trigger|procedure|function|event)\b", arg)
            arg = arg.rstrip(";").rstrip()
            if delimited: lines.append(f"DELIMITER //\n{s}: {arg}//\nDELIMITER ")
            else: lines.append(f"{hint}{s}: {arg}")
    # A program that just ended says no Quit: its connection goes after its last statement, with its locks.
    for s in names.values():
        mine = [n for n, l in enumerate(lines) if re.match(rf"(--.*\n|DELIMITER //\n)*{s}(:| leaves)", l)]
        if mine and not lines[mine[-1]].endswith(" leaves"): lines.insert(mine[-1] + 1, f"{s} leaves")
    body = ";\n".join(lines) + ";\n"
    open(f"{out}/{a}.sql", "w", errors="replace").write(body)
    print(a, len(names), "connections", len(lines), "statements", skipped, "left out", len(body), "bytes")
