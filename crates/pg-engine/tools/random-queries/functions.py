"""A query inside a function: the way run.py runs one in twenty (`FN`) beside those of `modes`.

The query is RETURN QUERY's or a FOR loop's in a PL/pgSQL function, or a LANGUAGE sql function's (volatile, so never
inlined), its parameters the function's; where it has none, one of its constants may be a variable. Now and then a volatile
function of the user's counts its calls beside it, in the select list or as a column's DEFAULT: how many values it gave is
asked. 18.6 runs the same function, and its answer is the one wanted.
"""
import re

from gen import quote

TICK = ("CREATE TEMP SEQUENCE IF NOT EXISTS rq_s; CREATE TEMP TABLE IF NOT EXISTS rq_d (a int); ALTER TABLE rq_d DROP COLUMN IF EXISTS k; "
        "CREATE OR REPLACE FUNCTION pg_temp.rq_tick() RETURNS bigint VOLATILE LANGUAGE {lang}; ALTER TABLE rq_d ADD COLUMN k bigint DEFAULT pg_temp.rq_tick()")
LANGS = ["plpgsql AS 'BEGIN RETURN nextval(''rq_s''); END'", "sql AS 'SELECT nextval(''rq_s'')'"]


def function(q, r, one, i):
    """(name of the way, the DDL, the message that asks the function) or None; `one(sql)`: 18.6's (error, rows)."""
    text, used = q.prepared()
    sig = ", ".join(q.params[k][0] for k in used)
    one("DEALLOCATE ALL")
    if one(f"PREPARE rq_t{f' ({sig})' if sig else ''} AS {text}")[0]:
        return None
    types = one("SELECT array_to_string(result_types, '|') FROM pg_prepared_statements WHERE name = 'rq_t'")[1]
    one("DEALLOCATE ALL")
    types = types and types[0][0]
    f, way = f"pg_temp.rq_f{i}", r.choice(["query", "query", "loop", "sql", "sql", "tick", "default"])
    if q.dml and way in ("tick", "default") or not types:
        way = r.choice(["query", "sql"])
    if not types and not q.dml:
        way = "sql"  # (No column, no statement of PL/pgSQL's: it wants a destination for `SELECT FROM t`.)
    call = f"{f}({', '.join(f'{quote(q.params[k][1][0])}::{q.params[k][0]}' for k in used)})"
    declare, sql = "", way == "sql" or way == "tick" and r.random() < .5
    at = [m for m in re.finditer(r"(?<=[<>=] )\d{1,9}\b(?! *[:.])", text) if text[:m.start()].count("'") % 2 == 0]
    if at and not used and not sql and r.random() < .5:
        m = r.choice(at)
        declare, text = f"DECLARE rq_v int := {m[0]}; ", text[:m.start()] + "rq_v" + text[m.end():]
    # (`character` and `bit` alone are of length 1.)
    whole = lambda t: re.sub(r"^bit\b(?! )", '"bit"', re.sub(r"^character\b(?! )", "bpchar", t))
    cols = [f"c{k} {whole(t)}" for k, t in enumerate(types.split("|"))] if types else []
    ddl, returns = "", "SETOF record" if types else "void"
    ask = f"SELECT * FROM {call} AS t({', '.join(cols)})" if types else f"SELECT 1 FROM (SELECT {call}) x"
    body = text
    if way in ("tick", "default"):
        ddl = TICK.replace("{lang}", r.choice(LANGS)) + "; "
    if way == "tick":
        body = f"SELECT q.*, pg_temp.rq_tick() FROM ({text}) q"
        ask = f"SELECT count(*), count(DISTINCT k) FROM {call} AS t({', '.join(cols + ['k bigint'])})"
    if way == "default":
        body, returns = f"INSERT INTO rq_d (a) {r.choice([f'SELECT 1 FROM ({text}) q', 'VALUES (1), (2), (3)', 'SELECT generate_series(1, 3)'])}", "void"
        ask = f"BEGIN; SELECT 1 FROM (SELECT {call}) x; SELECT count(*), count(DISTINCT k) FROM rq_d; ROLLBACK"
    if sql:
        code = body
    elif way == "loop":
        code = f"DECLARE rq_r record; {declare.replace('DECLARE ', '')}BEGIN FOR rq_r IN {body} LOOP RETURN NEXT rq_r; END LOOP; END"
    else:
        code = f"{declare}BEGIN {'' if returns == 'void' else 'RETURN QUERY '}{body}; END"
    ddl += f"CREATE FUNCTION {f}({sig}) RETURNS {returns} LANGUAGE {'sql' if sql else 'plpgsql'} AS $rq${code}$rq$"
    return "function " + way + (" sql" if way == "tick" and sql else ""), ddl, f"BEGIN; {ask}; {q.dml}; ROLLBACK" if q.dml else ask
