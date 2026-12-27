"""Metabase connected to a database: its sync, field scans and questions.

It takes minutes to start. With ROLL_METABASE_KEEP=1 it stays, and the next run, also of another port, asks the same one."""
import json, os, signal, subprocess as sp, time, urllib.request as u, pymysql, shutil
H = os.path.expanduser("~"); d = H + "/apps/mb"
c = pymysql.connect(host="127.0.0.1", port=3307, user="metabase", password="app-pw", database="metabase", autocommit=True).cursor()
for q in ("CREATE TABLE people (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(50), born DATE, city VARCHAR(30), active TINYINT(1), score DOUBLE)", "CREATE TABLE orders (id BIGINT PRIMARY KEY, person_id INT, total DECIMAL(10,2), at DATETIME, meta JSON, FOREIGN KEY (person_id) REFERENCES people (id))",
          "INSERT INTO people (name, born, city, active, score) VALUES ('A','1990-01-01','Rome',1,1.5),('B','1985-05-05','Oslo',0,2.5),('C',NULL,NULL,1,NULL)", "INSERT INTO orders VALUES (1,1,10.5,'2024-01-01 10:00:00','{\"a\": 1}'),(2,1,20,'2024-02-01 11:00:00',NULL),(3,2,5,'2024-02-15 12:00:00','{\"a\": 2}')", "CREATE VIEW big AS SELECT * FROM orders WHERE total > 6"): c.execute(q)
s = {}
def api(m, path, body=None):
    r = u.Request("http://127.0.0.1:8484/api" + path, method=m, data=None if body is None else json.dumps(body).encode(), headers={"Content-Type": "application/json", **s})
    with u.urlopen(r, timeout=60) as a: t = a.read(); return json.loads(t) if t else None
def well():
    try: return api("GET", "/health")["status"] == "ok"
    except Exception: return False
if not well():
    shutil.rmtree(d, ignore_errors=True); os.makedirs(d)
    p = sp.Popen([H + "/apps/rt/jre/bin/java", "-Xmx2g", "-XX:+AutoCreateSharedArchive", "-XX:SharedArchiveFile=" + H + "/apps/metabase.jsa", "-Dorg.quartz.scheduler.instanceId=roll1", "-jar", H + "/apps/rt/metabase.jar"], cwd=d, env={**os.environ, "MB_JETTY_PORT": "8484", "MB_JETTY_HOST": "127.0.0.1", "MB_CHECK_FOR_UPDATES": "false", "MB_ANON_TRACKING_ENABLED": "false", "MB_LOAD_SAMPLE_CONTENT": "false", "MB_PASSWORD_COMPLEXITY": "weak"}, stdout=open(d + "/log", "wb"), stderr=sp.STDOUT)
    open(d + "/pid", "w").write(str(p.pid))
    while not well():
        if p.poll() is not None: raise SystemExit("metabase ended: " + str(p.returncode))
        time.sleep(2)
try:
    known = api("GET", "/session/properties"); who = {"username": "r@example.com", "password": "abc12345"}
    s["X-Metabase-Session"] = api("POST", "/session", who)["id"] if known["has-user-setup"] else api("POST", "/setup", {"token": known["setup-token"], "user": {"first_name": "R", "last_name": "X", "email": "r@example.com", "password": "abc12345", "site_name": "t"}, "prefs": {"site_name": "t", "allow_tracking": False}})["id"]
    db = api("POST", "/database", {"engine": "mysql", "name": "m", "details": {"host": "127.0.0.1", "port": 3307, "dbname": "metabase", "user": "metabase", "password": "app-pw", "ssl": False}})["id"]
    api("POST", f"/database/{db}/sync_schema"); api("POST", f"/database/{db}/rescan_values")
    for _ in range(60):
        m = api("GET", f"/database/{db}/metadata")
        if len(m["tables"]) >= 3 and all(x["initial_sync_status"] == "complete" for x in m["tables"]): break
        time.sleep(1)
    # What a column is (a name, a city, a key) comes after the sync: until it stays the same for ten seconds.
    kinds, since = None, time.time()
    for _ in range(90):
        m = api("GET", f"/database/{db}/metadata"); now = sorted((x["name"], f["name"], str(f["semantic_type"])) for x in m["tables"] for f in x["fields"])
        if now != kinds: kinds, since = now, time.time()
        if time.time() - since > 10 and any(k == "type/Name" for _, _, k in now): break
        time.sleep(1)
    T = {x["name"]: x for x in m["tables"]}; F = {(x["name"], f["name"]): f["id"] for x in m["tables"] for f in x["fields"]}; print(list(T))
    o, pe = T["orders"]["id"], T["people"]["id"]; f = lambda a, b, **k: ["field", F[(a, b)], k or None]
    Q = [{"source-table": o}, {"source-table": o, "aggregation": [["count"], ["sum", f("orders", "total")], ["avg", f("orders", "total")]], "breakout": [f("orders", "at", **{"temporal-unit": "month"})]}, {"source-table": o, "aggregation": [["distinct", f("orders", "person_id")], ["stddev", f("orders", "total")]], "breakout": [["field", F[("people", "city")], {"source-field": F[("orders", "person_id")]}]]},
         {"source-table": pe, "filter": ["and", ["contains", f("people", "name"), "a", {"case-sensitive": False}], ["not-null", f("people", "born")]], "order-by": [["desc", f("people", "score")]], "limit": 5}, {"source-table": o, "filter": ["time-interval", f("orders", "at"), -30, "day"]}, {"source-table": o, "aggregation": [["count"]], "breakout": [f("orders", "total", binning={"strategy": "num-bins", "num-bins": 10})]}]
    Q += [{"source-table": o, "aggregation": [["count"]], "breakout": [f("orders", "at", **{"temporal-unit": n})]} for n in ("day", "week", "quarter", "year", "hour-of-day", "day-of-week", "month-of-year", "minute")]
    for q in Q:
        r = api("POST", "/dataset", {"database": db, "type": "query", "query": q}); print(r.get("status"), r.get("row_count"), (r.get("error") or "")[:200], json.dumps(r.get("data", {}).get("rows"))[:600])
    r = api("POST", "/dataset", {"database": db, "type": "native", "native": {"query": "SELECT city, COUNT(*) FROM people GROUP BY city"}}); print(r.get("status"), json.dumps(r.get("data", {}).get("rows")))
    print(sorted((x["name"], f["name"], f["base_type"], f["semantic_type"], f["database_type"]) for x in m["tables"] for f in x["fields"]))
    api("GET", f"/field/{F[('people', 'city')]}/values"); print("OK")
finally:
    if not os.environ.get("ROLL_METABASE_KEEP"): os.kill(int(open(d + "/pid").read()), signal.SIGTERM)
