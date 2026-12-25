import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Download, History, Play, Square, SquareTerminal } from "lucide-react";
import { JsonText } from "@/components/search/json-view";
import { useKept } from "@/components/agents/ui/kept";
import { useDraft } from "@/lib/drafts";
import { setKnown } from "@/lib/known";
import { formatCount } from "@/lib/format-count";
import { esReason, searchApi, type ConsoleResponse, type SearchIndex } from "@/lib/search-api";
import { profileShards, redactSecrets, requestIndex } from "@/lib/search-console";
import { formatJson } from "@/lib/search-docs";
import { Grid } from "../grid";
import { Bar } from "../nosql/bar";
import { CopyButton } from "../copy";
import { csvOf, marked } from "../nosql/cql-words";
import { inWords } from "../nosql/data";
import { Editor, type EditorHandle } from "../nosql/editor";
import { Before, Clock, download, oneLine, took, useHistory } from "../nosql/ran";
import { WholeRow } from "../nosql/table-rows";
import { Button, Say } from "../states";
import { tableOf, wholeOf, type Table } from "./answered";
import { Asks, type Asked } from "./asks";
import { BranchMenu } from "./branch-menu";
import { calledIn, indexesPath, inFull, useIndexes, useMade, useRecorded, useSearch, why } from "./data";
import { gathered, inOrder } from "./indexes";
import { madeOf } from "./made";
import { offersIn } from "./offers";
import { Profile } from "./profile";
import { curlOf, doesOf, fits, lostIn, namedOut, needsOf, requestAt, requestOf, requestsIn, tokenAt, tokensOf, Unsendable, type Request } from "./requests";
import { startsFor } from "./starts";
import "../nosql/tables.css";
import "../nosql/cql.css";
import "./console.css";

const CELL = 240;
/** What the engine says to a pattern where it takes only names. */
const NO_PATTERNS = /Wildcard expressions or all indices are not allowed/;
/** What a question counts is no older than this (ms). */
const RECENT = 60_000;

/** What one request came to. */
type Answer = { text: string; request?: Request; reads?: boolean; got?: ConsoleResponse; /** It never got there, or roll refused it. */ error?: string; /** Where it went wrong, from its own beginning. */ lost?: { from: number; to: number } | null; note?: string };
type Said = { answers: readonly Answer[]; /** Not run, after one that failed or a press on Stop. */ left: number };
type View = "table" | "json" | "time";
const VIEWS: Record<View, string> = { table: "Table", json: "JSON", time: "Where the time went" };

/** Asked whether something is there: that it isn't is an answer. */
const asksIf = (a: Answer) => a.request?.method === "HEAD" && (a.got?.status === 200 || a.got?.status === 404);
function troubleOf(a: Answer): { text: string; code: string } | undefined {
  if (a.error) return { text: a.error, code: "" };
  if (!a.got || a.got.status < 400 || asksIf(a)) return;
  let body: unknown;
  try {
    body = JSON.parse(a.got.body);
  } catch {
    body = undefined;
  }
  const said = esReason(body, a.got.status);
  const [, code = "", text = said] = /^(\w+): ([\s\S]+)$/.exec(said) ?? [];
  return { text: text[0].toUpperCase() + text.slice(1), code };
}

/** Requests to a branch, as the engine's documentation writes them. The one the caret is in runs, and only when somebody says so. */
export function Console() {
  const recorded = useRecorded();
  const { root, cluster: c, all, can, written, again } = useSearch();
  const indexes = useIndexes(c);
  const held = useMemo(() => (indexes.value ? inOrder(gathered(indexes.value), "size") : undefined), [indexes.value]);
  const [text, setText] = useDraft("console:" + root.id, () => "");
  const [view, look] = useDraft<View | "">("console-view:" + root.id, () => "");
  const [[from, to], select] = useState([0, 0]);
  const [history, remember] = useHistory("roll.search.console." + root.id, redactSecrets);
  const [said, say] = useState<Readonly<Record<string, Said>>>({});
  const [running, setRunning] = useState<{ on: string; at: number; of: number; from: number; stop?: boolean } | null>(null);
  const [shown, show] = useState(0);
  const [row, openRow] = useState<number>();
  const editor = useRef<EditorHandle>(null);
  const halted = useRef(false);
  const [counting, setCounting] = useState(false);
  const [asked, ask] = useState<Asked | null>(null);
  const question = useKept(asked);
  const name = calledIn(all, c);
  const asleep = c.status.state !== "loaded";

  const put = useCallback(
    (next: string, all = false) => {
      if (text.trim() && text !== next) remember(text);
      setText(next);
      // At once, so that ⌘↵ right after it runs it. The caret waits for the text, and goes where a word is missing.
      editor.current?.focus();
      const hole = /[^"]"(?="[^"])/.exec(next);
      requestAnimationFrame(() => (all ? editor.current?.focus(0, next.length) : editor.current?.focus(hole ? hole.index + 2 : next.length)));
    },
    [text, remember, setText],
  );
  // What another place wrote, once. What was typed is in the history.
  const used = useRef<typeof written>(null);
  useEffect(() => {
    if (!written || used.current === written) return;
    used.current = written;
    // Steps that belong together are run together.
    put(written.text, requestsIn(written.text).length > 1);
  }, [written, put]);
  useEffect(() => {
    if (matchMedia("(pointer: fine)").matches) editor.current?.focus();
  }, []);
  useEffect(() => {
    openRow(undefined);
    show(0);
  }, [c.id]);

  const requests = useMemo(() => requestsIn(text), [text]);
  /** The one the caret is in, or those that something is selected of. */
  const meant = useMemo(() => {
    if (text.slice(from, to).trim()) return requests.filter((r) => r.from < to && r.to > from);
    const at = requestAt(requests, from);
    return at ? [at] : [];
  }, [requests, text, from, to]);
  const parts = useMemo(() => tokensOf(text, requests.length > 1 ? meant : undefined), [text, requests, meant]);
  /** What they'd do. One whose body isn't whole yet is taken by its first line. */
  const { does, needs } = useMemo(() => {
    const read = meant.flatMap((r) => {
      for (const whole of [r, { ...r, text: r.text.split("\n")[0] }]) {
        try {
          return [requestOf(whole)];
        } catch {
          // Its first line alone, then.
        }
      }
      return [];
    });
    return { does: doesOf(read, held), needs: read.flatMap(needsOf) };
  }, [meant, held]);
  const refused = !can.manage && needs.includes("manage") ? "Only admins can run this" : !can.change && needs.includes("change") ? "You can look here, but not change anything" : "";

  /** Asks before something is taken away, by what's there now. `names`: the cluster has just refused a pattern. */
  const sure = async (ready: readonly Request[], names = c.destructive_requires_name) => {
    let known = held;
    let unread: string | undefined;
    if (!known || Date.now() - indexes.at > RECENT) {
      setCounting(true);
      try {
        const now = await searchApi.indices(c.id);
        known = inOrder(gathered(now), "size");
        setKnown<SearchIndex[]>(indexesPath(c.id), () => now);
      } catch (e) {
        known = undefined;
        unread = why(e);
      }
      setCounting(false);
      if (asleep) void again();
    }
    const { lost } = doesOf(ready, known);
    const refused = names ? lost.filter((l) => l.pattern) : [];
    const back = lost.every((l) => l.asks.startsWith("close")) ? `Opening ${lost.length > 1 || (lost[0].of?.length ?? 1) > 1 ? "them" : "it"} again undoes that.` : lost.every((l) => l.documents) && c.history_window_s ? `For ${inWords(c.history_window_s)}, ${name} can still go back to before it.` : "That can't be undone.";
    const yes = await new Promise<boolean>((answer) =>
      ask({
        losses: refused.length ? refused.slice(0, 1) : lost,
        refuses: !!refused.length,
        where: refused.length ? `So that one line can't take away more than somebody meant, only full names do. That's one of ${c.name}'s settings.` : `On ${inFull(all, c).replace(/,$/, "")}. ${back}`,
        name: c.name,
        unread,
        answer,
      }),
    );
    ask(null);
    if (!yes || !refused.length) return yes;
    // Written out, they're looked at once more and run by whoever wants that.
    const { by, of } = refused[0];
    const written = namedOut(ready[by], of!.map((k) => k.name));
    const { from, to } = ready[by].of;
    remember(text);
    setText(text.slice(0, from) + written + text.slice(to));
    requestAnimationFrame(() => editor.current?.focus(from, from + written.length));
    return false;
  };

  const exec = async () => {
    if (running || counting || asked || refused || !meant.length) return;
    const ready: Request[] = [];
    for (const r of meant) {
      try {
        ready.push(requestOf(r));
      } catch (e) {
        openRow(undefined);
        show(0);
        return say((was) => ({ ...was, [c.id]: { answers: [{ text: r.text, error: why(e), lost: e instanceof Unsendable && e.at !== undefined ? tokenAt(r.text, e.at) : null }], left: 0 } }));
      }
    }
    if (doesOf(ready).lost.length && !(await sure(ready))) return;
    halted.current = false;
    openRow(undefined);
    const began = performance.now();
    const answers: Answer[] = [];
    for (const [at, r] of ready.entries()) {
      if (halted.current) break;
      setRunning({ on: c.id, at, of: ready.length, from: began });
      remember(r.of.text);
      const of = { text: r.of.text, request: r, reads: needsOf(r).includes("contents") && r.method !== "DELETE" };
      try {
        const got = await searchApi.request(c.id, r.method, r.path, r.body);
        const lost = got.status >= 400 ? lostIn(text, r, got.body) : null;
        // Somebody who asks where the time went wants to see that first.
        if (/"profile"\s*:\s*\{/.test(got.body)) look("");
        answers.push({ ...of, got, lost: lost && { from: lost.from - r.of.from, to: lost.to - r.of.from } });
      } catch (e) {
        answers.push({ ...of, error: why(e) });
      }
      if (troubleOf(answers.at(-1)!)) break;
    }
    say((was) => ({ ...was, [c.id]: { answers, left: ready.length - answers.length } }));
    show(Math.max(0, answers.length - 1));
    setRunning(null);
    void again();
    if (doesOf(ready).says) void indexes.again();
    // The setting can also be made in the cluster itself, which only its own refusal tells.
    const last = answers.at(-1)!;
    if (last.got?.status === 400 && NO_PATTERNS.test(last.got.body) && doesOf([last.request!]).lost.some((l) => l.pattern)) await sure([last.request!], true);
  };

  const last = said[c.id];
  const answer = last?.answers[Math.min(shown, last.answers.length - 1)];
  const at = last?.answers.indexOf(answer!) ?? 0;
  const wrong = useMemo(() => answer && troubleOf(answer), [answer]);
  const place = useMemo(() => {
    const start = answer?.lost ? text.indexOf(answer.text) : -1;
    return start < 0 ? null : { from: start + answer!.lost!.from, to: start + answer!.lost!.to };
  }, [answer, text]);
  const got = answer?.got;
  /** One that's cut off isn't JSON any more: what came whole of it is. */
  const body = useMemo(() => (got?.truncated && /^\s*[[{]/.test(got.body) ? wholeOf(got.body) : (got?.body ?? "")), [got]);
  const json = !!got && (got.json || got.truncated);
  const table = useMemo(() => (got && got.status < 400 && json ? tableOf(body) : null), [got, json, body]);
  const profile = useMemo(() => {
    if (!got?.json || !/"profile"\s*:/.test(got.body)) return null;
    try {
      return profileShards(JSON.parse(got.body));
    } catch {
      return null;
    }
  }, [got]);
  const written_ = useMemo(() => (json ? formatJson(body) : body), [json, body]);
  const views = (["time", "table", "json"] as const).filter((v) => (v === "time" ? profile?.length : v === "table" ? table : true));
  const now = view && views.includes(view) ? view : views[0];

  // Its index's fields are offered as they're typed. Of a pattern, those of the largest it names.
  const about = meant[0] && requestIndex(meant[0].text.trim().split(/\s+/)[1] ?? "");
  const of = about && held?.find((h) => h.name === about || fits(about, h.name))?.name;
  const made = useMade(c, of || undefined);
  const fields = useMemo(() => (made.value ? madeOf(made.value).fields : []), [made.value]);
  const next = (t: string, caret: number, asked: boolean) => offersIn(t, caret, asked, held?.map((h) => h.name) ?? [], fields);

  const save = () => {
    download(csvOf(table!.columns.map((col) => ({ name: col.name, type: col.type ?? "" })), table!.rows), c.name);
    if (marked(table!.columns.map((col) => ({ name: col.name, type: col.type ?? "" })), table!.rows)) say((was) => ({ ...was, [c.id]: { ...was[c.id], answers: was[c.id].answers.map((a) => (a === answer ? { ...a, note: "In the file, text that starts with = + - or @ has a ' before it, so that a spreadsheet doesn't run it as a formula." } : a)) } }));
  };
  const many = meant.length > 1;
  return (
    <div className="ns-place">
      <Bar>
        <BranchMenu />
        <div className="ns-end">
          {!!meant.length && !running && (
            <span className="ns-does" data-changes={!!(refused || does.says) || undefined} title={does.says && `On ${name} ${many ? "they" : "it"} ${does.says}`}>
              {refused || (does.says ? `On ${name} it ${does.says}` : many ? "They only read" : "Only reads")}
              {!refused && asleep && " · wakes it"}
            </span>
          )}
          <Before all={history} put={put} />
          {counting ? (
            <Button className="ns-run" disabled>
              Counting
            </Button>
          ) : running ? (
            <Button className="ns-run" disabled={running.stop || running.at + 1 >= running.of} title={running.at + 1 < running.of ? "Stops after this one" : undefined} onClick={() => ((halted.current = true), setRunning({ ...running, stop: true }))}>
              {running.of > 1 && <Square />}
              {running.of > 1 ? `${running.at + 1} of ${running.of}` : "Running"}
              <Clock from={running.from} />
            </Button>
          ) : (
            <Button className="ns-run" data-main disabled={!meant.length || !!refused} onClick={() => void exec()}>
              <Play />
              {many ? `Run ${meant.length}` : "Run"}
              <kbd>⌘↵</kbd>
            </Button>
          )}
        </div>
      </Bar>
      <Editor ref={editor} label="Requests" value={text} change={setText} run={() => void exec()} select={(a, b) => (a !== from || b !== to) && select([a, b])} lost={place} parts={parts} next={next} indents hint={`GET /${held?.[0]?.name ?? "products"}/_search`} />
      <div className="ns-answer" data-asking={running?.on === c.id || undefined}>
        {!answer ? (
          <>
            {asleep && <p className="ns-notice">{`${name} is asleep. What you run wakes it.`}</p>}
            <Starts history={history} put={put} />
          </>
        ) : (
          <>
            {answer.note && <p className="ns-notice">{answer.note}</p>}
            {wrong && (
              <div className="ns-wrong" role="alert">
                <p>{wrong.text}</p>
                <small>
                  {[place && `Line ${text.slice(0, place.from).split("\n").length}`, wrong.code, at > 0 && `The ${at === 1 ? "one" : at} before it ran`, last.left > 0 && `${last.left === 1 ? "The one" : `The ${last.left}`} after it didn't run`].filter(Boolean).join(" · ")}
                </small>
              </div>
            )}
            {got && (
              <div className="ns-rowsof">
                {asksIf(answer) ? (
                  <Say title={got.status === 200 ? "Yes, it's there" : "No, it isn't there"} />
                ) : !got.body ? (
                  !wrong && <Say title="Done" />
                ) : wrong || now === "json" ? (
                  <div className="ns-written">
                    <pre tabIndex={0}>
                      <JsonText text={written_} json={json} />
                    </pre>
                    <CopyButton text={written_} label="Copy" />
                  </div>
                ) : now === "time" ? (
                  <Profile of={profile!} />
                ) : (
                  <Rows key={at} table={table!} row={row} open={openRow} />
                )}
              </div>
            )}
          </>
        )}
      </div>
      {question.value && <Asks key={question.key} of={question.value} open={question.open} gone={question.onExited} />}
      {answer?.request && (
        <footer className="ns-foot">
          {last.answers.length > 1 && (
            <div className="ns-two" role="group" aria-label="Answers">
              {last.answers.map((a, i) => (
                <button key={i} aria-pressed={i === at} title={oneLine(a.text)} data-bad={!!troubleOf(a) || undefined} onClick={() => (show(i), openRow(undefined))}>
                  {i + 1}
                </button>
              ))}
            </div>
          )}
          {!wrong && got?.body && views.length > 1 && (
            <div className="ns-two" role="group" aria-label="Show it as">
              {views.map((v) => (
                <button key={v} aria-pressed={v === now} onClick={() => look(v)}>
                  {VIEWS[v]}
                </button>
              ))}
            </div>
          )}
          {!wrong && table && (
            <span role="status">
              {table.total !== undefined && table.total > table.rows.length ? `${formatCount(table.rows.length)} of ${table.atLeast ? "more than " : ""}${formatCount(table.total)}` : formatCount(table.rows.length)} {(table.total ?? table.rows.length) === 1 ? table.of.slice(0, -1) : table.of}
            </span>
          )}
          {got?.truncated && <span title="Ask for fewer at once with size, or for some fields with _source">Only the first 4 MB came</span>}
          {last.left > 0 && !wrong && <span>{`${last.left} not run`}</span>}
          {got && <span className="ns-took">{took(got.took_ms)}</span>}
          {recorded && got && answer.reads && got.status < 400 && <span className="ns-kept">{recorded}</span>}
          <span className="se-ends">
            <CopyButton className="rp-place" text={curlOf(answer.request, c)} label="curl" />
            {!wrong && now === "table" && !!table?.rows.length && (
              <button className="rp-place" title="The rows that are here" onClick={save}>
                <Download />
                CSV
              </button>
            )}
          </span>
        </footer>
      )}
    </div>
  );
}

function Rows({ table, row, open }: { table: Table; row?: number; open: (row?: number) => void }) {
  const { columns, rows, of } = table;
  return (
    <>
      <Grid label="Answer" columns={columns} rows={rows} cut={CELL} current={row} open={open}>
        {!rows.length && <p className="ns-norows">No {of}</p>}
      </Grid>
      {rows[row!] && <WholeRow title={rows[row!][0] ?? `Row ${row! + 1}`} columns={columns.map((c) => ({ name: c.name, type: "" }))} row={rows[row!]} close={() => open(undefined)} />}
    </>
  );
}

/** Under an editor that hasn't run anything: what ran before, and what to begin with. */
function Starts({ history, put }: { history: readonly string[]; put: (text: string) => void }) {
  const { cluster: c, can } = useSearch();
  const indexes = useIndexes(c);
  const largest = useMemo(() => (indexes.value ? inOrder(gathered(indexes.value), "size").find((h) => !h.system && !h.closed)?.name : undefined), [indexes.value]);
  const made = useMade(c, largest);
  const starts = useMemo(() => startsFor(c.flavor, largest, made.value ? madeOf(made.value).fields : [], can), [c.flavor, largest, made.value, can]);
  return (
    <div className="ns-start se-begin">
      {history.length > 0 && (
        <section>
          <h3>Ran before</h3>
          {history.slice(0, 6).map((h) => (
            <button key={h} title={h} onClick={() => put(h)}>
              <History />
              <span>{oneLine(h)}</span>
            </button>
          ))}
        </section>
      )}
      <section>
        <h3>Start with</h3>
        {starts.map((s) => (
          <button key={s.name} title={s.text} onClick={() => put(s.text)}>
            <SquareTerminal />
            <b>{s.name}</b>
            <span>{oneLine(s.text)}</span>
          </button>
        ))}
      </section>
    </div>
  );
}
