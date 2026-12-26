#!/usr/bin/env python3
"""run.sh's: runs applications at once, each with a user and a database of its own name (password app-pw).
capture.py check|capture PORT OUT_DIR name=command ...   `capture` turns the server's general log on (convert.py reads it)."""
import os, re, subprocess as sp, sys
import pymysql
mode, port, out, apps = sys.argv[1], int(sys.argv[2]), sys.argv[3], dict(a.split("=", 1) for a in sys.argv[4:])
c = pymysql.connect(host="127.0.0.1", port=port, user="root", password=os.environ.get("ROLL_ROOT_PASSWORD", ""), autocommit=True, charset="utf8mb4").cursor()
ours = "ROLL_ROOT_PASSWORD" in os.environ  # Its users aren't made in SQL.
if mode == "capture":
    for q in ("SET GLOBAL general_log=OFF", "SET GLOBAL log_output='TABLE'", "TRUNCATE mysql.general_log"): c.execute(q)
for a in apps:
    c.execute(f"DROP DATABASE IF EXISTS `{a}`"); c.execute(f"CREATE DATABASE `{a}`")
    if not ours: c.execute(f"DROP USER IF EXISTS '{a}'@'%'"); c.execute(f"CREATE USER '{a}'@'%' IDENTIFIED BY 'app-pw'"); c.execute(f"GRANT ALL ON *.* TO '{a}'@'%'")
if mode == "capture": c.execute("SET GLOBAL general_log=ON")
ps = {a: sp.Popen(["bash", "-c", cmd], stdout=open(f"{out}/{a}.out", "wb"), stderr=sp.STDOUT, stdin=sp.DEVNULL) for a, cmd in apps.items()}
wrong = 0
for a, p in ps.items():
    try: rc = p.wait(1500)
    except sp.TimeoutExpired: p.kill(); rc = "it took too long"
    # (A program says OK when it got to its end: some tools say 0 whatever happened.)
    text = open(f"{out}/{a}.out", errors="replace").read()
    ended = rc == 0 and ("OK" in text or a in ("django", "laravel", "prisma"))
    errors = sorted(set(re.findall(r"ERROR \d{4}.*|WordPress database error [^\n]{0,120}|SQLSTATE\[\w+\].{0,120}", text)))
    good = ended and not errors; wrong += not good
    print(f"{a}: " + ("works" if good else f"runs to its end, with {len(errors)} errors: {errors[0][:160]}" if ended else f"stopped ({rc}), {out}/{a}.out: " + " / ".join(text.strip().splitlines()[-3:])[:300]), flush=True)
if mode == "capture":
    c = pymysql.connect(host="127.0.0.1", port=port, user="root", autocommit=True).cursor(); c.execute("SET GLOBAL general_log=OFF")
sys.exit(wrong > 0)
