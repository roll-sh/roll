import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { ArrowDown, Copy, Eye, RefreshCw, Search, Square, SquareTerminal, Unplug } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { copyOrSay } from "@/lib/notice";
import { api } from "@/lib/roll-api";
import { workspaceApi } from "@/lib/workspace-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { none, useNumbers } from "../numbers";
import { AskAdmins } from "../people";
import { Button, Failed, Heard, Lost, Say } from "../states";
import { why } from "../why";
import { Bar } from "../sql/bar";
import { Refused } from "../sql/dialect";
import { tokens } from "../sql/words";
import { Asleep } from "./asleep";
import { BranchMenu } from "./branch-menu";
import { branchPath, useDb } from "./data";
import { postgres } from "./dialect";
import { busy, laid, long, ms, runOf, sessionsOf, slowOf, stopSql, type Busy, type Session, type Slow, type Text } from "./queries";
import { useAsked, useCompute } from "./read";
import { run } from "./run";
import { COUNTS, runSaid, slowSaid, uncounted, useMissing, useTexts, type Texts } from "./texts";
import "./queries.css";

const columns = { calls: "Calls", mean: "On average", total: "In all" } as const;
type Column = keyof typeof columns;
const lastHour = { range: "1h" } as const;
/** A statement that has run for this long (s) is worth reading. Shorter ones are gone before anybody has. */
const WORTH = 2.5;

/** SQL somebody sent from here is there as `roll usr_…`, or the id of their token. Those say who it is. */
const SENT = /^roll (\w+)$/;
function useSessions(all: readonly Session[] | undefined) {
  const { project } = useOpenCard();
  const some = !!project.id && !!all?.some((s) => s.app?.startsWith("roll usr_"));
  const { value: known } = useKnown<[string, string][]>(some ? `names:${project.id}` : null, { read: () => workspaceApi.members(project.id).then((all) => all.map((m) => [m.user, m.handle])) });
  return useMemo(() => {
    const names = new Map(known);
    const called = (id: string) => `${names.get(id) ?? (id.startsWith("usr_") ? "Somebody" : "A token")}, in roll`;
    return all?.map((s) => ({ ...s, app: s.app && s.app.replace(SENT, (_, id: string) => called(id)) }));
  }, [all, known]);
}

/**
 * What runs on a branch now, and what was slow. Both are asked of its compute, so they're read when
 * somebody opens this or asks again, and over and over only while something runs, which keeps it awake anyway.
 * What a slow one says comes by itself for whoever may see it, always without its values. What runs now is
 * an app's work of this minute, so that waits until somebody asks.
 */
export function Queries() {
  const { card, can } = useOpenCard();
  const { branch } = useDb();
  const { id, asleep } = useCompute();
  const { asked, go } = usePageAddress();
  const [live, setLive] = useState(false);
  /** The compute whose running ones somebody asked to read. */
  const [wants, want] = useState<string>();
  const wanted = wants === id;
  const runSays = useTexts(id, runSaid);
  const slowSays = useTexts(id, slowSaid);
  const path = branchPath(card.ref, branch.id);
  const now = useAsked<Session[]>("running", async (endpoint) => sessionsOf(await api.activity(endpoint, false)), live ? 3000 : 0);
  const slow = useAsked<Slow[] | "uncounted">("slow", async (endpoint) => {
    try {
      return slowOf(await api.slowQueries(endpoint, false));
    } catch (e) {
      if (uncounted(e)) return "uncounted";
      throw e;
    }
  });
  // Those the pooled URL lets wait aren't in Postgres yet, so only the numbers know them.
  const numbers = useNumbers(asleep ? null : path, lastHour).value;
  const line = numbers && numbers !== none ? numbers.series.pooled_waiting_max : undefined;
  // The last two minutes: an older one says nothing of now.
  const waiting = Math.max(0, ...(line ?? []).slice(-2).map((n) => n ?? 0));
  const sessions = useSessions(asleep ? undefined : now.value);
  const all = useMemo(() => sessions && busy(sessions), [sessions]);
  const runs = !!all?.some((s) => s.does === "runs");
  useEffect(() => setLive(runs), [runs]);
  const session = all?.find((s) => s.pid === asked.item);
  const counted = Array.isArray(slow.value) ? slow.value : undefined;
  const reads = can.contents && !runSays.hidden && !slowSays.hidden;
  // Once for all of them, and then for what has begun since and goes on, or was opened.
  const runLacks = reads && wanted && !asleep && !!all && (!runSays.texts || all.some((s) => s.ours && (s.ran > WORTH || s === session) && !runSays.texts!.has(runOf(s))));
  useMissing(runSays, runLacks, now.at);
  // Together with their numbers, not after them.
  const slowLacks = reads && !asleep && (counted ? counted.some((s) => s.id && !slowSays.texts?.has(s.id)) : slow.value === undefined && !slowSays.texts);
  useMissing(slowSays, slowLacks, slow.at);

  if (!id) return <Say title="Nothing runs here">{`${branch.name} has no compute.`}</Say>;
  if (asleep && !slow.value)
    return (
      <div className="pg-place">
        <Bar>
          <BranchMenu />
        </Bar>
        <Asleep>What runs on it, and what was slow, can be read while its compute runs.</Asleep>
      </div>
    );
  // Said once, when neither could be read.
  if (!asleep && now.error && slow.error && !now.value && !slow.value)
    return (
      <div className="pg-place">
        <Bar>
          <BranchMenu />
        </Bar>
        <Failed what="its queries" error={slow.error} again={() => Promise.all([now.again(), slow.again()]).then(() => {})} />
      </div>
    );
  const open = (item: string | null) => go({ item: asked.item === item ? null : item }, true);
  /** Opening one asks for what it says. */
  const openRun = (pid: string | null) => {
    if (pid && pid !== asked.item) want(id);
    open(pid);
  };
  const statement = asked.item ? counted?.find((s) => s.id === asked.item) : undefined;
  const gone = asked.item && !session && !statement && counted && (asleep || all);
  // What stands where the text of one would be.
  const instead = (says: Texts, lacks: boolean) =>
    !reads ? (
      <>
        Only admins see what it says. <AskAdmins />
      </>
    ) : asleep ? (
      "What it says can be read while its compute runs."
    ) : says.error && !says.asking ? (
      "Couldn't read what it says."
    ) : says.asking || lacks ? (
      "Reading what it says"
    ) : (
      "Read again to see what it says."
    );
  return (
    <div className="pg-place">
      <Bar>
        <BranchMenu />
        <div className="pg-end">
          {reads ? (
            <Unread of={slowSays} />
          ) : (
            <span className="pg-only">
              Only admins see the text. <AskAdmins />
            </span>
          )}
          {!asleep && <Again at={Math.min(now.at, slow.at)} read={() => Promise.all([now.again(), slow.again(), reads && slowSays.ask(), reads && wanted && runSays.ask()])} />}
        </div>
      </Bar>
      {gone && <Lost clear={() => open(null)}>{/^\d{1,9}$/.test(asked.item!) ? "It isn't running any more." : "That query isn't among the slowest any more."}</Lost>}
      <div className="pg-split">
        <div className="pg-queries">
          {!asleep && (
            <section aria-label="Running now">
              <Heard of={now} what="what runs now">
                {() => (
                  <Running all={all!} sessions={sessions!} texts={runSays.texts} waiting={waiting} item={asked.item} open={openRun}>
                    {!reads || !all!.some((s) => s.ours) ? null : !wanted ? (
                      <button className="rp-place" onClick={() => want(id)}>
                        <Eye />
                        Show the text
                      </button>
                    ) : (
                      <Unread of={runSays} />
                    )}
                  </Running>
                )}
              </Heard>
            </section>
          )}
          <section aria-label="Slowest">
            <Heard of={slow} what="its slow queries">
              {(value) => (value === "uncounted" ? <Uncounted endpoint={id} done={slow.again} /> : <Slowest all={value} texts={slowSays.texts} coming={slowLacks && !slowSays.error} item={asked.item} open={open} />)}
            </Heard>
          </section>
        </div>
        {session && <SessionBeside key={session.pid} session={session} all={all!} text={runSays.texts?.get(runOf(session))} instead={wanted || !reads || asleep ? instead(runSays, runLacks) : <Show show={() => want(id)} />} at={now.at} open={openRun} again={now.again} endpoint={id} />}
        {!session && statement && <SlowBeside statement={statement} text={slowSays.texts?.get(statement.id!)} instead={instead(slowSays, slowLacks)} close={() => open(null)} />}
      </div>
    </div>
  );
}

const Show = ({ show }: { show: () => void }) => (
  <button className="pg-follow" onClick={show}>
    Show what it says
  </button>
);
/** Their numbers are here and what they say couldn't be read. */
const Unread = ({ of }: { of: Texts }) =>
  of.error &&
  !of.asking && (
    <button className="rp-place" title={why(of.error)} onClick={() => void of.ask()}>
      Couldn't read their text. Try again
    </button>
  );

/** Reads both again, and says how old they are. Written without React. */
function Again({ at, read }: { at: number; read: () => Promise<unknown> }) {
  const [asking, ask] = useState(false);
  const text = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const tell = () => {
      const s = (Date.now() - at) / 1000;
      text.current!.textContent = !at ? "" : s < 10 ? "Just read" : `Read ${long(Math.floor(s / 10) * 10)} ago`;
    };
    tell();
    const id = setInterval(tell, 2000);
    return () => clearInterval(id);
  }, [at]);
  return (
    <button
      className="rp-place pg-again"
      title="Read again"
      disabled={asking}
      onClick={() => {
        ask(true);
        void read().finally(() => ask(false));
      }}
    >
      <span ref={text} />
      <RefreshCw data-turning={asking || undefined} />
    </button>
  );
}

/** Up and down go from one to the next. */
function step(e: KeyboardEvent<HTMLElement>) {
  const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (!by || !(e.target instanceof HTMLElement)) return;
  const all = [...e.currentTarget.closest(".pg-queries")!.querySelectorAll<HTMLElement>("[data-query]")];
  const next = all[all.indexOf(e.target.closest<HTMLElement>("[data-query]")!) + by];
  if (!next) return;
  e.preventDefault();
  next.focus();
}

/** SQL on one line or several, with its names easier to find than its words. */
function Statement({ sql }: { sql: string }) {
  return (
    <code className="pg-sql">
      {tokens(postgres, sql).map((t) => (
        <span key={t.from} data-kind={t.text === "…" ? "value" : t.kind}>
          {t.text}
        </span>
      ))}
    </code>
  );
}

const who = (s: Session) => s.app ?? s.user;
/** What a query waits for: another one, or a transaction somebody left open. */
const heldBy = (s?: Session) => (s ? `Held up by the ${s.does === "left" ? "open transaction" : "query"} from ${who(s)}` : "Held up by another connection");
function Running({ all, sessions, texts, waiting, item, open, children }: { /** What to do about their text. */ children: ReactNode; all: readonly Busy[]; sessions: readonly Session[]; texts?: ReadonlyMap<string, Text | null>; /** Clients of the pooled URL without a connection. */ waiting: number; item?: string; open: (pid: string) => void }) {
  const resting = sessions.filter((s) => s.does === "rests" && s.ours).length;
  return (
    <>
      <header>
        <h2>Running now</h2>
        {resting > 0 && (
          <small>
            {resting} idle {resting === 1 ? "connection" : "connections"}
          </small>
        )}
        {waiting > 0 && (
          <small data-bad title="Clients of the pooled URL, in the last minute or two">
            {formatCount(waiting)} waiting for a connection
          </small>
        )}
        {children}
      </header>
      {all.map((s) => {
        /** What it waits for, a press away. */
        const leads = s.holds.length ? undefined : all.find((o) => s.waits.includes(o.pid));
        const text = texts?.get(runOf(s));
        return (
          <div key={s.pid} className="pg-liverow">
            <button data-query className="pg-live" data-tone={s.holds.length ? "danger" : s.waits.length ? "waits" : undefined} aria-expanded={s.pid === item} onKeyDown={step} onClick={() => open(s.pid)}>
              <i />
              {text ? <Statement sql={text.sql} /> : <em>{unshown(s, text)}</em>}
              {!leads && <span>{s.holds.length ? `Holds up ${s.holds.length === 1 ? who(s.holds[0]) : s.holds.length + " others"}` : s.waits.length ? heldBy() : who(s)}</span>}
              <small>{s.does === "left" ? `open ${long(s.open)}` : long(s.ran)}</small>
            </button>
            {leads && (
              <button className="pg-heldby" onClick={() => leads.pid !== item && open(leads.pid)}>
                {heldBy(leads)}
              </button>
            )}
          </div>
        );
      })}
      {!all.length && <p className="pg-none">Nothing at the moment</p>}
    </>
  );
}
const unshown = (s: Session, text: Text | null | undefined) => (!s.ours ? "Another role's statement" : text === null ? "Holds a password, so it isn't shown" : s.does === "left" ? "A transaction left open" : "A query");
/** What stands for a slow one while its text doesn't. */
const nameOf = (s: Slow) => (s.id ? "Query " + s.id.slice(0, 6) : "Can hold a password, so it isn't shown");

function Slowest({ all, texts, coming, item, open }: { all: readonly Slow[]; texts?: ReadonlyMap<string, Text>; /** What they say is on its way. */ coming: boolean; item?: string; open: (id: string) => void }) {
  const { asked, go } = usePageAddress();
  const { branch } = useDb();
  const [term, find] = useState("");
  const by: Column = asked.sort && asked.sort in columns ? (asked.sort as Column) : "mean";
  const found = useMemo(() => {
    const looked = term.trim().toLowerCase();
    return all.filter((s) => !looked || texts?.get(s.id ?? "")?.sql.toLowerCase().includes(looked)).sort((a, z) => z[by] - a[by]);
  }, [all, texts, term, by]);
  const most = all.reduce((n, s) => Math.max(n, s.total), 0) || 1;
  /** Then whose it is tells unread ones apart. */
  const roles = new Set(all.map((s) => s.role)).size > 1;
  return (
    <>
      <header className="pg-slowhead">
        <h2>Slowest</h2>
        {all.length > 6 && !!texts?.size && (
          <label className="pg-search">
            <Search />
            <input aria-label="Find a query" placeholder="Find" value={term} onChange={(e) => find(e.target.value)} />
          </label>
        )}
        {all.length > 0 &&
          (Object.keys(columns) as Column[]).map((c) => (
            <button key={c} aria-pressed={c === by} onClick={() => go({ sort: c === "mean" ? null : c }, true)}>
              {c === by && <ArrowDown />}
              {columns[c]}
            </button>
          ))}
      </header>
      {found.map((s, i) => (
        <button key={s.id ?? i} data-query className="pg-slow" disabled={!s.id} aria-expanded={!!s.id && s.id === item} onKeyDown={step} onClick={() => open(s.id!)}>
          {texts?.has(s.id ?? "") ? <Statement sql={texts.get(s.id!)!.sql} /> : coming && s.id ? <em className="pg-coming" aria-label="Reading what it says" /> : (
            <em className="pg-unread">
              {nameOf(s)}
              {roles && s.id && <b> by {s.role ?? "a role that's gone"}</b>}
            </em>
          )}
          <span title={`${s.calls.toLocaleString("en-US")} ${s.calls === 1 ? "call" : "calls"}`} data-one={s.calls === 1 || undefined}>{formatCount(s.calls)}</span>
          <span>{ms(s.mean)}</span>
          <span>
            <em>
              <i style={{ transform: `scaleX(${s.total / most})` }} />
            </em>
            <b>{ms(s.total)}</b>
          </span>
        </button>
      ))}
      {!found.length && <p className="pg-none">{all.length ? "No query has that in it" : `Nothing has run on ${branch.name} since it began to count`}</p>}
    </>
  );
}

/** The extension that counts isn't in this branch. */
function Uncounted({ endpoint, done }: { endpoint: string; done: () => Promise<void> }) {
  const { can } = useOpenCard();
  const { branch } = useDb();
  const [state, set] = useState<"" | "making" | (string & {})>("");
  const start = async () => {
    set("making");
    try {
      await api.createExtension(endpoint, COUNTS);
      await done();
    } catch (e) {
      set(why(e));
    }
  };
  return (
    <>
      <header>
        <h2>Slowest</h2>
      </header>
      <Say
        title={`${branch.name} doesn't count its queries yet`}
        action={
          can.change && (
            <Button data-main disabled={state === "making"} onClick={() => void start()}>
              {state === "making" ? "Starting" : state ? "Try again" : "Start counting"}
            </Button>
          )
        }
      >
        {state && state !== "making" ? (
          state
        ) : (
          <>
            {`Postgres can count how often each one runs and how long it takes, without its values. That adds its extension ${COUNTS} to ${branch.name}.`} {!can.change && <AskAdmins />}
          </>
        )}
      </Say>
    </>
  );
}

const Fact = ({ name, children }: { name: string; children: ReactNode }) => (
  <div>
    <dt>{name}</dt>
    <dd>{children}</dd>
  </div>
);

function SlowBeside({ statement: s, text, instead, close }: { statement: Slow; text?: Text; instead: ReactNode; close: () => void }) {
  const { db, write } = useDb();
  const { can } = useOpenCard();
  // How Postgres would run it with any value: `generic_plan` came with 16.
  const plan = can.contents && text?.whole && db.pg_version >= 16 && /^\(*\s*(select|with|insert|update|delete|merge|values)\b/i.test(text.sql);
  return (
    <Beside
      title={`${ms(s.mean)} on average`}
      close={close}
      actions={
        text && (
          <button className="rp-place rp-more" title="Copy the query" aria-label="Copy the query" onClick={() => void copyOrSay(text.sql)}>
            <Copy />
          </button>
        )
      }
    >
      {text ? (
        <pre className="pg-whole">
          <Statement sql={laid(text.sql)} />
        </pre>
      ) : (
        <p className="pg-why">{instead}</p>
      )}
      <dl className="pg-facts">
        <Fact name="Calls">{s.calls.toLocaleString("en-US")}</Fact>
        <Fact name="In all">{ms(s.total)}</Fact>
        <Fact name="Rows a call">{s.calls ? Number((s.rows / s.calls).toFixed(1)).toLocaleString("en-US") : 0}</Fact>
        {s.cached !== null && <Fact name="Read from memory">{s.cached}%</Fact>}
        <Fact name="Role">{s.role ?? "One that's gone"}</Fact>
      </dl>
      {plan && (
        <Button onClick={() => write(`explain (generic_plan)\n${laid(text!.sql)};`)}>
          <SquareTerminal />
          Explain it in SQL
        </Button>
      )}
    </Beside>
  );
}

type Props = { session: Busy; all: readonly Busy[]; /** Null when it holds a password. */ text?: Text | null; instead: ReactNode; /** When it was read (ms). */ at: number; open: (pid: string | null) => void; again: () => Promise<void>; endpoint: string };
function SessionBeside({ session: s, all, text, instead, at, open, again, endpoint }: Props) {
  const { branch } = useDb();
  const { can } = useOpenCard();
  /** The statement whose values somebody asked for. */
  const [valued, value] = useState("");
  const [said, say] = useState("");
  const [stopping, set] = useState(false);
  const left = s.does === "left";
  const bare = valued === runOf(s);
  const stop = async () => {
    const sure = left
      ? await confirmAction(`Close this connection to ${branch.name}? What its transaction changed is undone.`, { action: "Close it", danger: true })
      : await confirmAction(`Stop this query on ${branch.name}? Whoever sent it gets an error, and what its transaction changed is undone.`, { action: "Stop it", danger: true });
    if (!sure) return;
    set(true);
    say("");
    try {
      const { results } = await run(endpoint, stopSql(s, (Date.now() - at) / 1000), { seconds: 10 });
      const done = results.at(-1)?.rows.length;
      await again();
      if (done) open(null);
      else say("It had finished already.");
    } catch (e) {
      say(e instanceof Refused && e.code === "42501" ? "It runs as another role, which can't be stopped from here." : why(e));
    }
    set(false);
  };
  const other = (o: Session) => (
    <button key={o.pid} className="pg-follow" onClick={() => open(o.pid)}>
      {who(o)} <small>{o.pid}</small>
    </button>
  );
  return (
    <Beside title={left ? `Left open for ${long(s.open)}` : `Running for ${long(s.ran)}`} close={() => open(null)}>
      {left && <p className="pg-why">It began a transaction and has said nothing since, so it still holds what it locked.{text && " This is the last it ran."}</p>}
      {text ? (
        <pre className="pg-whole">
          <Statement sql={laid(bare ? text.said : text.sql)} />
        </pre>
      ) : (
        <p className="pg-why">{!s.ours || text === null ? unshown(s, text) + "." : instead}</p>
      )}
      {text && text.sql !== text.said.trim() && !bare && (
        <button className="pg-follow" onClick={() => value(runOf(s))}>
          Show its values
        </button>
      )}
      <dl className="pg-facts">
        {s.holds.length > 0 && <Fact name="Holds up">{s.holds.map(other)}</Fact>}
        {s.waits.length > 0 && <Fact name="Held up by">{s.waits.map((pid) => other(all.find((o) => o.pid === pid) ?? ({ pid, user: "A connection", app: null } as Session)))}</Fact>}
        {!left && <Fact name="Transaction open">{long(s.open)}</Fact>}
        {s.app && <Fact name="App">{s.app}</Fact>}
        <Fact name="Role">{s.user}</Fact>
        <Fact name="Process">{s.pid}</Fact>
      </dl>
      {can.change && can.contents && s.ours && (
        <Button disabled={stopping} onClick={() => void stop()}>
          {left ? <Unplug /> : <Square />}
          {stopping ? "Stopping" : left ? "Close its connection" : "Stop it"}
        </Button>
      )}
      {said && (
        <p className="pg-why" role="status">
          {said}
        </p>
      )}
    </Beside>
  );
}
