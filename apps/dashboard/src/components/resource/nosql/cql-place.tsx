import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Download, History, ListTree, Play, Square, Table2 } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { isCqlError, nosqlApi, type CqlResult, type CqlRows } from "@/lib/nosql-api";
import { applyCompletion, complete, quoteIdent, selectAll, shellCommand, splitStatements, traceEventsQuery } from "@/lib/nosql-cql";
import { redactSql } from "@/lib/sql-console";
import { Grid, type GridRow } from "../grid";
import { Pick } from "../settings";
import { Button, Say } from "../states";
import { Bar } from "./bar";
import { BranchMenu } from "./branch-menu";
import { CopyButton } from "../copy";
import { csvOf, does, lostAt, marked, onlyReads, spacesFor, tokens, withoutPlace } from "./cql-words";
import { calledIn, inFull, inWords, useNosql, useRecorded, useSchema, why } from "./data";
import { Editor, type EditorHandle, type Offer } from "./editor";
import { Before, Clock, download, oneLine, took, useHistory } from "./ran";
import { CELL, WholeRow } from "./table-rows";
import { largest, tablesOf, type Table } from "./tables";
import "./tables.css";
import "./cql.css";

/** What one statement came to. */
type Answer = { cql: string; keyspace: string; ms: number; result?: CqlResult; rows?: readonly GridRow[]; next?: string | null; /** Instead of an answer. */ note?: string; error?: string; trace?: readonly GridRow[] | string };
/** What each branch said last: another's is never shown as this one's. */
type Said = { answers: readonly Answer[]; /** Statements that weren't run, after one that failed or a press on Stop. */ left: number };
type Running = { branch: string; at: number; of: number; from: number; stop?: boolean };
const failed = (a: Answer) => (a.error ? { code: "", text: a.error } : a.result && isCqlError(a.result) ? { code: NAMES[a.result.code_name.toUpperCase()] ?? a.result.code_name, text: a.result.error } : undefined);

/** cqlsh's names for what went wrong. */
const NAMES: Record<string, string> = { SERVER_ERROR: "ServerError", PROTOCOL_ERROR: "ProtocolError", BAD_CREDENTIALS: "AuthenticationFailed", UNAVAILABLE: "Unavailable", OVERLOADED: "Overloaded", IS_BOOTSTRAPPING: "IsBootstrapping", TRUNCATE_ERROR: "TruncateError", WRITE_TIMEOUT: "WriteTimeout", READ_TIMEOUT: "ReadTimeout", READ_FAILURE: "ReadFailure", FUNCTION_FAILURE: "FunctionFailure", WRITE_FAILURE: "WriteFailure", SYNTAX_ERROR: "SyntaxException", UNAUTHORIZED: "Unauthorized", INVALID: "InvalidRequest", CONFIG_ERROR: "ConfigurationException", ALREADY_EXISTS: "AlreadyExists", UNPREPARED: "Unprepared" };

/** CQL on a branch. It says before it runs whether it can change anything, and only runs when somebody says so. */
export function Cql() {
  const recorded = useRecorded();
  const { root, db, all, written, again } = useNosql();
  const schema = useSchema(db);
  const [cql, setCql] = useDraft("cql:" + root.id, () => "");
  const [keyspace, enter] = useDraft("cql-keyspace:" + root.id, () => "");
  const [tracing, trace] = useDraft("cql-trace:" + root.id, () => false);
  const [picked, pick] = useState("");
  const [history, remember] = useHistory("roll.nosql.history." + root.id, redactSql);
  const editor = useRef<EditorHandle>(null);
  const [said, say] = useState<Readonly<Record<string, Said>>>({});
  const [running, setRunning] = useState<Running | null>(null);
  const [row, openRow] = useState<number>();
  const [shown, show] = useState(0);
  const [steps, showSteps] = useState(false);
  const [asking, ask] = useState(false);
  const halted = useRef(false);
  const name = calledIn(all, db);
  const last = said[db.id];
  const tables = useMemo(() => (schema.value ? largest(tablesOf(schema.value)) : []), [schema.value]);

  const put = useCallback(
    (text: string) => {
      if (cql.trim() && cql !== text) remember(cql);
      setCql(text);
      requestAnimationFrame(() => editor.current?.focus(text.length));
    },
    [cql, remember, setCql],
  );
  // What another place wrote, once. What was typed is in the history.
  const used = useRef<typeof written>(null);
  useEffect(() => {
    if (!written || used.current === written) return;
    used.current = written;
    put(written.cql);
    if (written.keyspace) enter(written.keyspace);
  }, [written, put, enter]);
  useEffect(() => {
    if (matchMedia("(pointer: fine)").matches) editor.current?.focus();
  }, []);
  useEffect(() => {
    openRow(undefined);
    show(0);
  }, [db.id]);

  const what = picked.trim() ? picked : cql;
  const reads = useMemo(() => onlyReads(what), [what]);
  const changes = useMemo(() => (reads ? "" : does(what).all), [what, reads]);
  const empty = !what.trim();

  const change = (i: number, next: Partial<Answer>) => say((was) => ({ ...was, [db.id]: { ...was[db.id], answers: was[db.id].answers.map((a, k) => (k === i ? { ...a, ...next } : a)) } }));
  const exec = async (source: string, inside = keyspace) => {
    const all_ = splitStatements(source);
    if (running || !all_.length) return;
    const { lost, yes } = does(source);
    if (lost) {
      // Taking the branch back would take back what everybody wrote since, so that isn't the advice.
      const back = db.history_retention ? `For ${inWords(db.history_retention)} you can get it back: make a branch from the moment before, and copy it from there.` : `${name} keeps no history, so it can't be undone.`;
      if (!(await confirmAction(`${lost[0].toUpperCase() + lost.slice(1)}? On ${inFull(all, db)}. ${back}`, { action: yes, danger: true }))) return;
    }
    remember(source);
    halted.current = false;
    openRow(undefined);
    showSteps(false);
    const from = performance.now();
    const answers: Answer[] = [];
    let [now, traced, made] = [inside, tracing, false];
    for (const [at, statement] of all_.entries()) {
      if (halted.current) break;
      setRunning({ branch: db.id, at, of: all_.length, from });
      const shell = shellCommand(statement);
      if (shell) {
        const on = /^on$/i.test(shell.arg);
        if (shell.cmd === "TRACING" && (on || /^off$/i.test(shell.arg))) trace((traced = on));
        const note = shell.cmd === "TRACING" ? `Tracing is ${traced ? "on" : "off"}.` : shell.cmd === "CLEAR" || shell.cmd === "CLS" ? "" : `${shell.cmd} is a command of cqlsh itself, and only CQL runs here. roll nosql cqlsh ${db.name} has all of them.`;
        if (note) answers.push({ cql: statement, keyspace: now, ms: 0, note });
        continue;
      }
      const began = performance.now();
      try {
        const result = await nosqlApi.cql(db.id, { query: statement, ...(now && { keyspace: now }), ...(traced && { trace: true }) });
        if (result.keyspace) now = result.keyspace;
        made ||= result.kind === "schema_change";
        answers.push({ cql: statement, keyspace: now, ms: result.elapsed_ms ?? performance.now() - began, result, ...(result.kind === "rows" && { rows: result.rows, next: result.page_state }) });
      } catch (e) {
        answers.push({ cql: statement, keyspace: now, ms: performance.now() - began, error: why(e) });
      }
      if (failed(answers.at(-1)!)) break;
    }
    enter(now);
    say((was) => ({ ...was, [db.id]: { answers, left: all_.length - answers.length } }));
    show(Math.max(0, answers.length - 1));
    setRunning(null);
    void again();
    if (made) void schema.again();
  };
  const go = () => void exec(what);

  const answer = last?.answers[Math.min(shown, last.answers.length - 1)];
  const at = last?.answers.indexOf(answer!) ?? 0;
  const wrong = answer && failed(answer);
  const place = useMemo(() => {
    const from = wrong ? cql.indexOf(answer!.cql) : -1;
    const lost = from < 0 ? null : lostAt(answer!.cql, wrong!.text);
    return lost && { from: from + lost.from, to: from + lost.to };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `wrong` follows from the answer
  }, [answer, cql]);

  const id = answer?.result && !isCqlError(answer.result) ? answer.result.tracing_id : undefined;
  /** Its steps are written after its answer, so they're asked for a few times. */
  const readSteps = async () => {
    openRow(undefined);
    showSteps(true);
    if (Array.isArray(answer?.trace) || !id) return;
    const said = await stepsOf(db.id, id);
    change(at, { trace: said });
  };
  const more = async () => {
    if (!answer?.next || asking) return;
    ask(true);
    try {
      const r = await nosqlApi.cql(db.id, { query: answer.cql, page_state: answer.next, ...(answer.keyspace && { keyspace: answer.keyspace }) });
      if (isCqlError(r)) throw new Error(r.error);
      if (r.kind === "rows") change(at, { rows: [...answer.rows!, ...r.rows], next: r.page_state });
    } catch (e) {
      change(at, { next: null, note: why(e) });
    }
    ask(false);
  };

  const save = () => {
    const { columns } = answer!.result as CqlRows;
    download(csvOf(columns, answer!.rows!), db.name);
    if (marked(columns, answer!.rows!)) change(at, { note: "In the file, text that starts with = + - or @ has a ' before it, so that a spreadsheet doesn't run it as a formula." });
  };
  const spaces = useMemo(() => (schema.value?.keyspaces ?? []).filter((k) => !k.system || k.name === keyspace).map((k) => k.name), [schema.value, keyspace]);
  const parts = useMemo(() => tokens(cql), [cql]);
  /** This branch's names and CQL's own words, as they're typed. */
  const next = (text: string, at: number, asked: boolean): Offer | null => {
    if (!asked && !/[\w."]$/.test(text.slice(0, at))) return null;
    const all = complete(text, at, schema.value ?? null, keyspace || null);
    const take = (c: (typeof all.items)[number]) => () => {
      const { text: to, pos } = applyCompletion(text, all, c);
      return { text: to, at: pos };
    };
    // A table is found by its own name too, whichever keyspace it's in.
    const word = /\b(?:FROM|INTO|UPDATE|TRUNCATE|TABLE)\s+(\w+)$/i.exec(text.slice(0, at))?.[1].toLowerCase();
    if (word && !/\bCREATE\s+TABLE\s+\w+$/i.test(text.slice(0, at)))
      for (const t of tables) if (t.keyspace.name !== keyspace && t.name.toLowerCase().startsWith(word)) all.items.push({ label: `${t.keyspace.name}.${t.name}`, insert: `${quoteIdent(t.keyspace.name)}.${quoteIdent(t.name)}`, kind: "table", detail: "table" });
    return { from: all.from, items: all.items.map((c) => ({ name: c.label, kind: c.kind, note: c.kind === "keyword" ? undefined : (c.detail ?? c.kind), take: take(c) })) };
  };
  const mine = running?.branch === db.id;
  return (
    <div className="ns-place">
      <Bar>
        <BranchMenu />
        <Pick plain label="Keyspace" value={keyspace} onChange={enter} options={[["", "No keyspace"], ...[...new Set([...spaces, ...(keyspace ? [keyspace] : [])])].map((k) => [k, k] as const)]} />
        <div className="ns-end">
          {!empty && !running && (
            <span className="ns-does" data-changes={!reads || undefined} title={changes && `On ${name} it ${changes}`}>
              {reads ? (picked.trim() ? "The selection only reads" : "Only reads") : `On ${name} ${picked.trim() ? "the selection" : "it"} ${changes}`}
              {db.state !== "running" && " · wakes it"}
            </span>
          )}
          <button className="rp-place ns-trace" aria-pressed={tracing} title="Records each step of what runs, which makes it slower" onClick={() => trace(!tracing)}>
            <ListTree />
            <span>{tracing ? "Tracing" : "Trace"}</span>
          </button>
          <Before all={history} put={put} />
          {running ? (
            <Button className="ns-run" disabled={running.stop || running.at + 1 >= running.of} title={running.at + 1 < running.of ? "Stops after this statement" : undefined} onClick={() => ((halted.current = true), setRunning({ ...running, stop: true }))}>
              {running.of > 1 && <Square />}
              {running.of > 1 ? `${running.at + 1} of ${running.of}` : "Running"}
              <Clock from={running.from} />
            </Button>
          ) : (
            <Button className="ns-run" data-main disabled={empty} onClick={go}>
              <Play />
              {picked.trim() ? "Run selection" : "Run"}
              <kbd>⌘↵</kbd>
            </Button>
          )}
        </div>
      </Bar>
      <Editor ref={editor} label="CQL" value={cql} change={setCql} run={go} select={(from, to) => pick(cql.slice(from, to))} lost={place} parts={parts} next={next} hint={`${selectAll(tables[0]?.keyspace.name ?? "app", tables[0]?.name ?? "items")} LIMIT 100;`} />
      <div className="ns-answer" data-asking={mine || undefined}>
        {!answer ? (
          <>
            {db.state !== "running" && <p className="ns-notice">{`${name} is asleep. What you run wakes it.`}</p>}
            <Start history={history} tables={tables} put={put} />
          </>
        ) : (
          <>
            {answer.result?.warnings?.map((w) => (
              <p key={w} className="ns-notice">
                {w}
              </p>
            ))}
            {answer.note && answer.rows && <p className="ns-notice">{answer.note}</p>}
            {wrong ? (
              <Trouble
                {...wrong}
                line={place ? cql.slice(0, place.from).split("\n").length : 0}
                before={at}
                left={last.left}
                spaces={answer.keyspace && !/no keyspace/i.test(wrong.text) ? [] : spacesFor(answer.cql, wrong.text, schema.value)}
                run={(k) => {
                  enter(k);
                  void exec(what, k);
                }}
              />
            ) : (
              <div className="ns-rowsof">
                {steps ? <Steps of={answer.trace} /> : <Shown answer={answer} row={row} open={openRow} more={answer.next && !asking ? () => void more() : undefined} />}
                {!steps && answer.rows?.[row!] && <WholeRow title={`Row ${row! + 1}`} columns={(answer.result as CqlRows).columns} row={answer.rows[row!]} close={() => openRow(undefined)} />}
              </div>
            )}
          </>
        )}
      </div>
      {answer && (
        <footer className="ns-foot">
          {last.answers.length > 1 && (
            <div className="ns-two" role="group" aria-label="Answers">
              {last.answers.map((a, i) => (
                <button
                  key={i}
                  aria-pressed={i === at}
                  title={a.cql}
                  data-bad={!!failed(a) || undefined}
                  onClick={() => {
                    show(i);
                    openRow(undefined);
                    showSteps(false);
                  }}
                >
                  {i + 1}
                </button>
              ))}
            </div>
          )}
          {answer.rows && !steps && (
            <span role="status">
              {answer.next ? "The first " : ""}
              {formatCount(answer.rows.length)} {answer.rows.length === 1 ? "row" : "rows"}
            </span>
          )}
          {last.left > 0 && !wrong && <span>{`${last.left} not run`}</span>}
          {answer.ms > 0 && <span className="ns-took">{took(answer.ms)}</span>}
          {id && (
            <button className="rp-place" onClick={() => (steps ? showSteps(false) : void readSteps())}>
              {steps ? "Show the answer" : "Show its steps"}
            </button>
          )}
          <span className="ns-kept">{recorded && "What runs here is recorded"}</span>
          {!!answer.rows?.length && !steps && (
            <button className="rp-place" title="The rows that are here" onClick={save}>
              <Download />
              CSV
            </button>
          )}
        </footer>
      )}
    </div>
  );
}

async function stepsOf(id: string, session: string): Promise<readonly GridRow[] | string> {
  try {
    for (let i = 1; i <= 4; i++) {
      const r = await nosqlApi.cql(id, { query: traceEventsQuery(session), page_size: 500 });
      if (isCqlError(r)) return r.error;
      if (r.kind === "rows" && r.rows.length) return r.rows;
      await new Promise((done) => setTimeout(done, 250 * i));
    }
    return "The database wrote no steps down for it.";
  } catch (e) {
    return why(e);
  }
}
const STEPS = [{ name: "Step", type: "text" }, { name: "Machine", type: "text" }, { name: "After (µs)", type: "int" }, { name: "Thread", type: "text" }];
function Steps({ of }: { of: Answer["trace"] }) {
  if (!of) return <Say title="Reading its steps" />;
  if (typeof of === "string") return <Say title="No steps">{of}</Say>;
  return <Grid label="Steps" columns={STEPS} rows={of} open={() => {}} />;
}

/** What a statement that worked answered. */
function Shown({ answer: { result: r, rows, note }, row, open, more }: { answer: Answer; row?: number; open: (row: number) => void; more?: () => void }) {
  if (!r || isCqlError(r)) return <Say title={note ?? "Done"} />;
  if (r.kind === "set_keyspace") return <Say title={`Now in ${r.keyspace}`} />;
  if (r.kind === "schema_change") {
    const { change, target, keyspace, name } = r.schema_change;
    return <Say title={`${change.charAt(0) + change.slice(1).toLowerCase()} the ${target.toLowerCase()} ${name ? `${keyspace}.${name}` : keyspace}`} />;
  }
  if (r.kind !== "rows" || !rows) return <Say title="Done" />;
  const text = r.columns.findIndex((c) => c.name === "create_statement");
  // DESCRIBE answers with the CQL itself, which is read as text.
  if (text >= 0) return <Written cql={rows.map((v) => v[text] ?? "").join("\n\n")} />;
  if (!r.columns.length) return <Say title="Done" />;
  return (
    <Grid label="Answer" columns={r.columns} rows={rows} cut={CELL} current={row} open={open} end={more}>
      {!rows.length && <p className="ns-norows">No rows</p>}
    </Grid>
  );
}
const Written = ({ cql }: { cql: string }) => (
  <div className="ns-written">
    <pre tabIndex={0}>{cql}</pre>
    <CopyButton text={cql} label="Copy" />
  </div>
);

function Trouble({ code, text, line, before, left, spaces, run }: { code: string; text: string; line: number; /** Statements that ran before it. */ before: number; left: number; spaces: readonly string[]; run: (keyspace: string) => void }) {
  const others = [before && `The ${before === 1 ? "one" : before} before it ran`, left && `${left === 1 ? "The one" : `The ${left}`} after it didn't run`].filter(Boolean);
  return (
    <div className="ns-wrong" role="alert">
      <p>{withoutPlace(text)}</p>
      <small>{[line ? `Line ${line}` : "", code, ...others].filter(Boolean).join(" · ")}</small>
      {spaces.slice(0, 3).map((k) => (
        <Button key={k} onClick={() => run(k)}>
          Run it in {k}
        </Button>
      ))}
    </div>
  );
}

/** Under an editor that hasn't run anything: what to begin with. */
function Start({ history, tables, put }: { history: readonly string[]; tables: readonly Table[]; put: (cql: string) => void }) {
  const from = history.length ? history.slice(0, 6) : tables.slice(0, 6).map((t) => `${selectAll(t.keyspace.name, t.name)} LIMIT 100;`);
  if (!from.length) return null;
  const Icon = history.length ? History : Table2;
  return (
    <div className="ns-start">
      <h3>{history.length ? "Ran before" : "Start with"}</h3>
      {from.map((cql) => (
        <button key={cql} title={cql} onClick={() => put(cql)}>
          <Icon />
          <span>{oneLine(cql)}</span>
        </button>
      ))}
    </div>
  );
}
