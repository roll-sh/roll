"""empties.py <18.6 port> <seconds an area> [<EMPTY>]: per area, of the queries 18.6 answers and run.py would compare: rows at all; of those with a SubPlan: none run; its value differs between rows (in the select list: two values in the result; in a filter: rows kept and removed)"""
import sys,os,random,time,collections,json; os.environ["RANDOM_QUERIES_PG"]=sys.argv[1]; sys.dont_write_bytecode=True; import run
E=float(sys.argv[3]) if len(sys.argv)>3 else getattr(run,"EMPTY",0)
def nodes(p):
    yield p
    for c in p.get("Plans",[]): yield from nodes(c)
for area in os.environ.get("AREAS","everyday classes constructs passed nested equal placed deep outer items ctes leaks").split():
    end=time.time()+float(sys.argv[2]); C=collections.Counter(); seed=700
    while time.time()<end:
        r=random.Random(f"{area}-{seed}"); kind=run.KINDS.get(area,run.gen); sc=kind.Schema(r); s=run.Side(int(sys.argv[1]),f"em{seed}_{area}",sc.tz,1); s.c.simple("SET statement_timeout = 0"); [run.answer(s.c.simple(q)) for q in sc.ddl()]; s.open(); [s.c.simple(x) for x in ("SET jit = off","SET max_parallel_workers_per_gather = 0","SET statement_timeout = 700")]; g=kind.G(r,sc)
        for i in range(60):
            if time.time()>end: break
            q=g.query(area)
            if q.dml: continue
            try: a=run.answer(s.c.simple(q.render(0)))
            except Exception: s.open(); continue
            if a[0]: continue
            C["asked"]+=1
            if not a[1] and random.Random(f"{area}-{seed}-{i}-none").random()<E: continue
            C["n"]+=1; C["rows"]+=bool(a[1]); e=run.answer(s.c.simple("EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON, TIMING OFF, SUMMARY OFF, BUFFERS OFF) "+q.render(0)))
            if e[0]: continue
            top=json.loads(e[1][0][0])[0]["Plan"]; N=list(nodes(top)); sp=[x for x in N if x.get("Parent Relationship")=="SubPlan"]
            if not sp: continue
            C["sub"]+=1; run_=any(x["Actual Loops"]>0 for x in sp); C["none"]+=not run_
            cols=[k for k,o in enumerate(top.get("Output",[])) if "SubPlan" in o]; v=any(len({x[k] for x in a[1] if k<len(x)})>1 for k in cols)
            v|=any("SubPlan" in str(x.get("Filter",""))+str(x.get("Join Filter","")) and x["Actual Rows"]>0 and x.get("Rows Removed by Filter",0)+x.get("Rows Removed by Join Filter",0)>0 for x in N); C["vary"]+=v
        s.drop(); seed+=1
    p=lambda a,b: 100*C[a]//max(1,C[b]); print(f"{area:10} {C['n']:5} of {C['asked']:5} compared: rows {p('rows','n'):3} %; with a SubPlan {C['sub']:4}: none run {p('none','sub'):3} %, differs between rows {p('vary','sub'):3} %",flush=True)
