import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Download, History, Play, Square, Table2 } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { confirmAction } from "@/components/confirm-dialog";
import { useMarkBusy } from "@/components/mark-state";
import { useDraft } from "@/lib/drafts";
import { formatCount } from "@/lib/format-count";
import { NoAnswer } from "@/lib/in-time";
import { destructive, redactSql, toCsv } from "@/lib/sql-console";
import { useLate } from "../doing";
import { Grid } from "../grid";
import { Button, Say } from "../states";
import { AnswerRow, type Result } from "./answer";
import { Bar } from "./bar";
import { Refused, wasStopped, wouldWrite, type Dialect } from "./dialect";
import { Editor, type EditorHandle } from "./editor";
import { useSql } from "./host";
import { useTables } from "./read";
import type { Table } from "./tables";
import { asks, changes, fates, goes, lostAt, meant } from "./words";

/** Statements this browser ran here before, newest first, never with a password in them. */
const kept = 20;
function useHistory(scope: string) {
  const key = "roll.sql.history." + scope;
  const [all, set] = useState<readonly string[]>(() => {
    try {
      const h: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
      return Array.isArray(h) ? h.filter((x) => typeof x === "string").slice(0, kept) : [];
    } catch {
      return [];
    }
  });
  const remember = useCallback(
    (sql: string) =>
      set((was) => {
        const said = redactSql(sql.trim());
        if (!said) return was;
        const next = [said, ...was.filter((x) => x !== said)].slice(0, kept);
        try {
          localStorage.setItem(key, JSON.stringify(next));
        } catch {}
        return next;
      }),
    [key],
  );
  return [all, remember] as const;
}

type Ran = { sql: string; /** It ran as SQL that only reads. */ reads: boolean; results: readonly Result[]; ms: number; notices: readonly string[]; as?: string; cut?: boolean };
type Wrong = { sql: string; reads: boolean; error: Error; after: number };
type Said = { ran?: Ran; wrong?: Wrong };
type Running = { branch: string; from: number; /** Where it runs, which may not be the branch that's open. */ stop?: () => Promise<unknown>; stopping?: boolean };

type ConsoleProps = {
  /** It asks before anything that writes, and not only before what takes something away. */
  guarded?: boolean;
  /** How long backups can bring back what's lost, as "7 days": null when nothing can, left out while that isn't known. */
  back?: string | null;
  /** Where somebody sees what still runs, after an answer was lost. */
  running?: () => void;
};
/** SQL on a branch. It says before it runs whether it can change anything, and only runs when somebody says so. */
export function Console({ guarded, back, running: seeRunning }: ConsoleProps) {
  const { dialect, id, at: branch, asleep, menu, written, run, stop, count: counted, again: hear } = useSql();
  const { value: { tables } = { tables: none }, again: readTables } = useTables();
  const [sql, setSql] = useDraft("sql:" + id, () => "");
  const [picked, pick] = useState("");
  const [history, remember] = useHistory(id);
  const editor = useRef<EditorHandle>(null);
  /** What each branch said last: another's is never shown as this one's. */
  const [said, say] = useState<Readonly<Record<string, Said>>>({});
  const [running, setRunning] = useState<Running | null>(null);
  const [row, openRow] = useState<number>();
  const [shown, show] = useState(0);
  const { ran, wrong } = said[branch.id] ?? {};

  const put = useCallback(
    (text: string) => {
      if (sql.trim() && sql !== text) remember(sql);
      setSql(text);
      requestAnimationFrame(() => editor.current?.focus(text.length));
    },
    [sql, remember, setSql],
  );
  // What another place wrote, once. What was typed is in the history.
  const used = useRef<typeof written>(null);
  useEffect(() => {
    if (!written || used.current === written) return;
    used.current = written;
    put(written.sql);
  }, [written, put]);
  useEffect(() => {
    if (matchMedia("(pointer: fine)").matches) editor.current?.focus();
  }, []);
  useEffect(() => openRow(undefined), [branch.id]);

  const what = picked.trim() ? picked : sql;
  const reads = useMemo(() => dialect.onlyReads(what), [dialect, what]);
  const empty = !what.trim();
  const busy = !!running;
  /** Counting what would go, before it asks. */
  const [counting, count] = useState(false);
  useMarkBusy(busy || counting);
  /** The branch that's open, for a question that's ready late. */
  const here = useRef<string>(undefined);
  useEffect(() => {
    here.current = branch.id;
    return () => void (here.current = undefined);
  }, [branch.id]);

  const exec = async (statement: string, asReads: boolean) => {
    if (busy || counting || !statement.trim()) return;
    if (!asReads) {
      const lost = goes(dialect, statement);
      const harm = destructive(statement, dialect.syntax).length > 0 || /\b(every row|drops)\b/.test(changes(dialect, statement));
      if (harm || guarded) {
        count(!!lost);
        const rows = lost && (await counted(lost.count));
        count(false);
        if (here.current !== branch.id) return;
        const { says, finds } = asks(dialect, statement, branch.name, { rows, back });
        if (!(await confirmAction(says, { action: `Run on ${branch.name}`, danger: harm || !!lost, code: finds }))) return;
      }
    }
    remember(statement);
    const mark = Math.random().toString(36).slice(2, 12);
    const from = performance.now();
    setRunning({ branch: branch.id, from, stop: stop && (() => stop(mark)) });
    openRow(undefined);
    let next: Said;
    try {
      const out = await run(statement, { reads: asReads, mark });
      next = { ran: { sql: statement, reads: asReads, results: out.results, ms: out.took_ms, notices: out.notices ?? [], as: out.ran_as, cut: out.cut } };
      show(Math.max(0, out.results.filter((r) => r.columns.length).length - 1));
    } catch (error) {
      next = { wrong: { sql: statement, reads: asReads, error: error as Error, after: performance.now() - from } };
    }
    say((was) => ({ ...was, [branch.id]: next }));
    setRunning(null);
    void hear();
    // A table more, or one that's bigger.
    if (!asReads) void readTables();
  };
  const go = () => void exec(what, reads);
  const halt = () => {
    if (!running?.stop) return;
    setRunning({ ...running, stopping: true });
    // When it can't be stopped it goes on, and says so by still running.
    running.stop().catch(() => setRunning((now) => now && { ...now, stopping: false }));
  };

  const at = wrong && !wasStopped(wrong.error) && sql.includes(wrong.sql) ? place(dialect, sql, wrong) : null;
  const instead = wrong && at && wrong.error instanceof Refused ? meant(dialect, sql, wrong.error, at, tables) : null;
  const answers = useMemo(() => ran?.results.filter((r) => r.columns.length > 0) ?? [], [ran]);
  const answer = answers[Math.min(shown, answers.length - 1)] as Result | undefined;
  const columns = useMemo(() => answer?.columns.map((name) => ({ name })) ?? [], [answer]);
  const mine = running?.branch === branch.id;
  const late = useLate(running?.from);

  return (
    <div className="pg-place">
      <Bar>
        {menu}
        <div className="pg-end">
          {late && (
            <span className="pg-does" role="status">
              Still running
            </span>
          )}
          {!empty && !busy && (
            <span className="pg-does" data-spare>
              {picked.trim() ? "The selection " + (reads ? "only reads" : `can change ${branch.name}`) : reads ? "Only reads" : `Can change ${branch.name}`}
              {asleep && ` · wakes ${branch.name}`}
            </span>
          )}
          <Before all={history} put={put} />
          {running ? (
            <Button className="pg-run" disabled={running.stopping || !running.stop} onClick={halt}>
              {running.stop && <Square />}
              {!running.stop ? "Running" : running.stopping ? "Stopping" : "Stop"}
              <Clock from={running.from} />
            </Button>
          ) : (
            <Button className="pg-run" data-main disabled={empty || counting} onClick={go}>
              <Play />
              {picked.trim() ? "Run selection" : reads || empty ? "Run" : `Run on ${branch.name}`}
              <kbd>⌘↵</kbd>
            </Button>
          )}
        </div>
      </Bar>
      <Editor ref={editor} value={sql} change={setSql} run={go} select={pick} lost={at} tables={tables} hint={`select * from ${tables[0] ? named(dialect, tables[0]) : "orders"} limit 100;`} />
      <div className="pg-answer" data-asking={mine || undefined}>
        {wrong ? (
          <Trouble
            wrong={wrong}
            line={at ? sql.slice(0, at.from).split("\n").length : 0}
            instead={instead}
            fix={() => {
              setSql(sql.slice(0, at!.from) + instead + sql.slice(at!.to));
              requestAnimationFrame(() => editor.current?.focus(at!.from + instead!.length));
            }}
            write={wrong.reads && wouldWrite(wrong.error) ? { name: branch.name, run: () => void exec(wrong.sql, false) } : undefined}
            look={wrong.error instanceof NoAnswer && !wrong.reads ? seeRunning : undefined}
          />
        ) : ran ? (
          <>
            {ran.notices.map((n) => (
              <p key={n} className="pg-notice">
                {n}
              </p>
            ))}
            <div className="pg-rows">
              {answer?.columns[0] === "QUERY PLAN" ? (
                // Its lines are indented, which is how it's read.
                <pre className="pg-plan">{answer.rows.map(([line]) => line).join("\n")}</pre>
              ) : answer ? (
                <Grid key={shown + ran.sql} label="Answer" columns={columns} rows={answer.rows} current={row} open={openRow}>
                  {!answer.rows.length && <p className="pg-norows">No rows</p>}
                </Grid>
              ) : (
                <Say title={fates(dialect, ran.sql).every((f) => f === "open") ? "Nothing was kept" : "Done"}>{changed(dialect, ran)}</Say>
              )}
              {answer && row !== undefined && answer.rows[row] && <AnswerRow columns={answer.columns} row={answer.rows[row]} at={row} close={() => openRow(undefined)} />}
            </div>
          </>
        ) : (
          <Start history={history} tables={tables} put={put} />
        )}
      </div>
      {ran && !wrong && (
        <footer className="pg-foot">
          {answers.length > 1 && (
            <div className="pg-two" role="group" aria-label="Answers">
              {answers.map((_, i) => (
                <button
                  key={i}
                  aria-pressed={answers[i] === answer}
                  onClick={() => {
                    show(i);
                    openRow(undefined);
                  }}
                >
                  {i + 1}
                </button>
              ))}
            </div>
          )}
          {answer && (
            <span role="status">
              {ran.cut ? "The first " : ""}
              {formatCount(answer.rows.length)} {answer.rows.length === 1 ? "row" : "rows"}
            </span>
          )}
          {ran.results.length > answers.length && answer && <span>{changed(dialect, ran)}</span>}
          <span>{took(ran.ms)}</span>
          {ran.as && <span title={`The role ${ran.as}`}>As {branch.name}'s own role</span>}
          {!!answer?.rows.length && (
            <button className="rp-place pg-csv" onClick={() => download(answer, branch.name)}>
              <Download />
              CSV
            </button>
          )}
        </footer>
      )}
    </div>
  );
}
const none: readonly Table[] = [];
const named = (d: Dialect, t: Table) => (t.schema === d.home ? "" : d.word(t.schema) + ".") + d.word(t.name);
const took = (ms: number) => (ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`);
/** "5 rows changed", and what of it wasn't kept. */
function changed(d: Dialect, { sql, results }: { sql: string; results: readonly Result[] }) {
  const became = fates(d, sql);
  const rows = (what: string, end: string) => {
    const n = results.reduce((sum, r, i) => sum + (r.columns.length || (became[i] ?? "kept") !== what ? 0 : r.affected), 0);
    return n ? `${formatCount(n)} ${n === 1 ? "row" : "rows"} ${end}` : "";
  };
  const open = rows("open", "not kept");
  return [rows("kept", "changed"), rows("back", "taken back"), became.includes("open") && `${open ? open + ": the" : "The"} transaction has no commit`].filter(Boolean).join(", ");
}
function place(d: Dialect, sql: string, { sql: ran, error }: Wrong) {
  const at = lostAt(d, ran, error.message, error instanceof Refused ? error.from : undefined);
  const from = sql.indexOf(ran);
  return at && { from: from + at.from, to: from + at.to };
}
/** Every row that came back, also those that aren't on screen. */
function download({ columns, rows }: Result, branch: string) {
  const url = URL.createObjectURL(new Blob([toCsv(columns, rows)], { type: "text/csv" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `${branch.replace(/[^\w.-]+/g, "-")}-query.csv`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** How long it's been running, written without React. */
function Clock({ from }: { from: number }) {
  const text = useRef<HTMLSpanElement>(null);
  // (Its end runs before the ref is cleared; an effect's comes after, with a tick in between.)
  useLayoutEffect(() => {
    const tell = () => (text.current!.textContent = ((performance.now() - from) / 1000).toFixed(1) + " s");
    tell();
    const id = setInterval(tell, 100);
    return () => clearInterval(id);
  }, [from]);
  return <span className="pg-clock" ref={text} aria-hidden />;
}

type TroubleProps = { wrong: Wrong; line: number; instead: string | null; fix: () => void; write?: { name: string; run: () => void }; /** It may still run, or have gone through: where that's seen. */ look?: () => void };
function Trouble({ wrong, line, instead, fix, write, look }: TroubleProps) {
  const { error, after } = wrong;
  if (wasStopped(error))
    return (
      <p className="pg-wrong" role="status" data-calm>
        Stopped after {took(after)}
      </p>
    );
  return (
    <div className="pg-wrong" role="alert">
      <p>{write ? "This would change something, and it ran as SQL that only reads. Nothing was changed." : error.message}</p>
      <small>{[line ? `Line ${line}` : "", !write && error instanceof Refused ? error.code : ""].filter(Boolean).join(" · ")}</small>
      {instead && <Button onClick={fix}>Use {instead}</Button>}
      {write && <Button onClick={write.run}>Run it on {write.name}</Button>}
      {look && <Button onClick={look}>See what&apos;s running now</Button>}
    </div>
  );
}

const oneLine = (sql: string) => sql.replace(/\s+/g, " ").slice(0, 200);
/** What ran before. A click puts it in the editor and doesn't run it. */
function Before({ all, put }: { all: readonly string[]; put: (sql: string) => void }) {
  const [open, show] = useState(false);
  if (!all.length) return null;
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place" aria-label="Ran before" title="Ran before">
        <History />
      </PopoverTrigger>
      <PopoverPopup align="end" className="pg-pick pg-before">
        <div>
          <div role="list" aria-label="Ran before">
            {all.map((h) => (
              <button
                key={h}
                title={h}
                onClick={() => {
                  show(false);
                  put(h);
                }}
              >
                <span>{oneLine(h)}</span>
              </button>
            ))}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
/** Under an editor that hasn't run anything: what to begin with. */
function Start({ history, tables, put }: { history: readonly string[]; tables: readonly Table[]; put: (sql: string) => void }) {
  const { dialect } = useSql();
  const from = history.length ? history.slice(0, 6).map((sql) => ({ sql, name: oneLine(sql) })) : tables.slice(0, 6).map((t) => ({ sql: `select * from ${named(dialect, t)} limit 100;`, name: `select * from ${named(dialect, t)} limit 100;` }));
  if (!from.length) return null;
  const Icon = history.length ? History : Table2;
  return (
    <div className="pg-start">
      <h3>{history.length ? "Ran before" : "Start with"}</h3>
      {from.map((f) => (
        <button key={f.sql} title={f.sql} onClick={() => put(f.sql)}>
          <Icon />
          <span>{f.name}</span>
        </button>
      ))}
    </div>
  );
}
