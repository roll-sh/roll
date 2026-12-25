import { lazy, Suspense, useEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { BookOpen, Eye, Pin, SquareTerminal, Undo2 } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { esRaw, indexPath } from "@/lib/search-api";
import { fillPoints, type AnalyticsList, type AnalyticsRange, type QueryRow, type SearchAnalytics } from "@/lib/search-analytics";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { PlaceTools } from "../named";
import { AskAdmins } from "../people";
import { Folded, Pick } from "../settings";
import { Button, Heard, Say } from "../states";
import { clockAt, dateAt } from "../trace";
import { BranchMenu } from "./branch-menu";
import { engine, madePath, markOf, pathOf, useIndexes, useMade, useRecorded, useSearch, useTyped, useWords, why } from "./data";
import { give } from "./give";
import { theOne } from "./indexes";
import { share } from "./overview";
import { because, countOf, emptyOf, freeSet, givingOf, inFields, LISTS, meansSaid, PICKED, RANGES, ruleOf, searchFor, setsOf } from "./searches";
import "../nosql/tables.css";
import "../nosql/branches.css";
import "../nosql/activity.css";
import "./indexes.css";
import "./searches.css";

const Words = lazy(() => import("./words-place").then((m) => ({ default: m.Words })));

const times = (n: number) => (n === 1 ? "Once" : `${formatCount(n)} times`);
const isList = (v: string | undefined): v is AnalyticsList => LISTS.some(([l]) => l === v);

/**
 * What people search for in a branch: how often is there for everybody and wakes nothing. The words are
 * read when somebody presses for them, are recorded as opened, and live in here.
 */
export function Searches() {
  const recorded = useRecorded();
  const { cluster: c, can } = useSearch();
  const { asked, go } = usePageAddress();
  const range: AnalyticsRange = RANGES.find(([r]) => r === asked.range)?.[0] ?? "7d";
  const list = isList(asked.list) ? asked.list : "no_results";
  const heard = useTyped(c.id, range, asked.index);
  /** Another stretch of time reads its own. */
  const { shown, reading, wrong, show } = useWords(range, asked.index);
  const [one, open] = useState("");
  const [rule, start] = useState("");
  useEffect(() => open(""), [c.id]);
  const kept = heard.value?.indices ?? [];
  const row = shown && [...shown.no_results, ...shown.top, ...shown.low_ctr].find((r) => r.query === one);

  if (asked.make === "words")
    return (
      <Suspense fallback={null}>
        <Words word={rule} used={() => start("")} tests={heard.value} close={() => (start(""), go({ make: null, item: null }))} />
      </Suspense>
    );
  return (
    <div className="ns-place">
      <PlaceTools
        of={
          <>
            <BranchMenu />
            {(kept.length > 1 || asked.index) && (
              <Pick plain label="Index" value={asked.index ?? ""} onChange={(index) => (open(""), go({ index: index || null }, true))} options={[["", "Every index"], ...[...new Set([...kept, ...(asked.index ? [asked.index] : [])])].map((i) => [i, i] as const)]} />
            )}
          </>
        }
      >
        {wrong && (
          <span className="ns-says" role="alert" data-bad="">
            {wrong}
          </span>
        )}
        {!!kept.length && !shown && can.contents && (
          <button className="rp-place se-gap" disabled={reading} onClick={show} title={recorded}>
            <Eye />
            {reading ? "Reading" : wrong ? "Try again" : "Show the words"}
          </button>
        )}
        <button className="rp-place se-gap" aria-label="Synonyms and rules" title="Synonyms and rules" onClick={() => go({ make: "words" })}>
          <BookOpen />
          <span className="se-long">Synonyms and rules</span>
        </button>
        <Pick plain label="How long" value={range} onChange={(range) => go({ range }, true)} options={RANGES} />
      </PlaceTools>
      {!!kept.length && (
        <div className="ns-bar">
          <div className="ns-two" role="group" aria-label="Show">
            {LISTS.map(([l, name]) => (
              <button key={l} aria-pressed={l === list} onClick={() => (open(""), go({ list: l === "no_results" ? null : l }, true))}>
                {name}
              </button>
            ))}
          </div>
        </div>
      )}
      <div className="ns-split">
        <div className="ns-acts" onKeyDown={step}>
          <Heard of={heard} what="what people search for">
            {(a) => (kept.length ? <Kept a={shown ?? a} list={list} words={!!shown} one={one} open={open} index={asked.index} /> : <None index={asked.index} />)}
          </Heard>
        </div>
        {row && (
          <One
            key={row.query + (asked.index ?? "")}
            row={row}
            clicks={shown.totals.clicks > 0}
            index={asked.index ?? (kept.length === 1 ? kept[0] : undefined)}
            all={kept}
            pin={() => (start(row.query), go({ make: "words" }))}
            close={() => open("")}
          />
        )}
      </div>
    </div>
  );
}

/** Up and down go from one to the next. */
function step(e: KeyboardEvent<HTMLElement>) {
  const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  const all = by ? [...e.currentTarget.querySelectorAll<HTMLElement>("button.se-word")] : [];
  const at = all.indexOf(e.target as HTMLElement);
  if (at < 0 || !all[at + by!]) return;
  e.preventDefault();
  all[at + by!].focus();
}

/** Nothing is kept until somebody says so for an index: it's what their visitors typed. */
function None({ index }: { index?: string }) {
  const { cluster: c, can } = useSearch();
  const { go } = usePageAddress();
  const one = theOne(useIndexes(c).value);
  if (index)
    return (
      <Say title={`Nothing is kept of ${index}`} action={<Button onClick={() => go({ index: null }, true)}>Every index</Button>}>
        Either nobody searched in it in this time, or it doesn&apos;t keep what people search for.
      </Say>
    );
  return (
    <Say
      title="See what people search for"
      action={
        can.change && (
          <Button data-main onClick={() => go({ place: "indexes", index: one })}>
            {one ? `Open ${one}` : "Choose an index"}
          </Button>
        )
      }
    >
      An index can keep the words people type and how often, for 30 days. It&apos;s off until somebody opens the index and turns on &ldquo;Keep what people search for&rdquo;, because the words are your visitors&apos;.
    </Say>
  );
}

function Kept({ a, list, words, one, open, index }: { a: SearchAnalytics; list: AnalyticsList; words: boolean; one: string; open: (q: string) => void; index?: string }) {
  const recorded = useRecorded();
  const { cluster: c, can, write } = useSearch();
  const { go } = usePageAddress();
  const rows = a[list];
  const clicks = a.totals.clicks > 0;
  const missed = list === "no_results";
  /** Its columns after the words: what they're called, and what one of them has there. */
  const columns: (readonly [string, (r: QueryRow) => string])[] = missed
    ? [["Times", (r) => formatCount(r.no_hits)], ["How often", (r) => (r.no_hits === r.searches ? "Always" : share(r.no_hits / r.searches))]]
    : [["Times", (r) => formatCount(r.searches)], ["Finds", (r) => (r.no_hits === r.searches ? "Nothing" : r.avg_hits == null ? "" : formatCount(Math.round(r.avg_hits)))], ...(clicks ? [["Picked", (r: QueryRow) => (r.no_hits === r.searches || r.ctr == null ? "" : share(r.ctr))] as const] : [])];
  const facts = [
    ["Searches", formatCount(a.totals.searches)],
    ["Found nothing", a.totals.no_hit_rate === null ? "None" : share(a.totals.no_hit_rate)],
    ...(clicks ? [["Picked something", share(a.totals.ctr ?? 0)]] : []),
    ...(a.totals.conversions ? [["Led to something", formatCount(a.totals.conversions)]] : []),
  ];
  return (
    <>
      <section>
        <dl className="ns-figures se-figures">
          {facts.map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd>{v}</dd>
            </div>
          ))}
        </dl>
        <Over a={a} />
      </section>
      <section>
        <header className="se-wordhead">
          <h2>{LISTS.find(([l]) => l === list)![1]}</h2>
          {rows.length > 0 && columns.map(([n]) => <small key={n}>{n}</small>)}
        </header>
        {rows.map((r, i) => {
          const cells = (
            <>
              <strong>{words ? r.query : <s aria-label="Hidden" style={{ "--w": `${40 + ((i * 37) % 53)}px` } as CSSProperties} />}</strong>
              {columns.map(([n, read]) => (
                <span key={n}>{read(r)}</span>
              ))}
            </>
          );
          const look = { className: "se-word", "data-picked": columns.length > 2 || undefined };
          return words ? (
            <button key={r.query} {...look} aria-expanded={r.query === one} onClick={() => open(r.query === one ? "" : r.query)}>
              {cells}
            </button>
          ) : (
            <div key={i} {...look}>
              {cells}
            </div>
          );
        })}
        {!rows.length && <p>{emptyOf(list, a)}</p>}
        {list === "low_ctr" && !clicks && (
          <Folded title="What to send">
            <Picked index={index ?? a.indices[0]} write={can.manage ? write : undefined} />
          </Folded>
        )}
        <p className="se-under-words">
          {words ? recorded : can.contents ? "" : <>The words are hidden from you. <AskAdmins environment={markOf(c)} /></>}
        </p>
      </section>
      <section>
        <header>
          <h2>What&apos;s kept</h2>
        </header>
        <p>
          The words and how often, by the hour, for 30 days. Never who typed them. Kept for{" "}
          {a.indices.map((i, n) => (
            <span key={i}>
              {n > 0 && ", "}
              <button className="ns-follow" onClick={() => go({ place: "indexes", index: i, list: null })}>
                {i}
              </button>
            </span>
          ))}
          , and turned on or off with each index.
        </p>
      </section>
    </>
  );
}

function Picked({ index, write }: { index: string; write?: (text: string) => void }) {
  const text = PICKED(index);
  return (
    <div className="ns-code">
      <pre>{text}</pre>
      {write && (
        <div>
          <button className="rp-button" title="It's only written there. You run it" onClick={() => write(text)}>
            <SquareTerminal />
            Write it in Console
          </button>
        </div>
      )}
    </div>
  );
}

/** How often by the hour or day, and how much of it found nothing. */
function Over({ a }: { a: SearchAnalytics }) {
  const [at, look] = useState<number>();
  const all = useMemo(() => fillPoints(a), [a]);
  const most = Math.max(1, ...all.map((p) => p.searches));
  const daily = a.step_s >= 86_400;
  const said = (s: number) => (daily ? dateAt(s) : `${dateAt(s)}, ${clockAt(s)}`);
  const p = at === undefined ? undefined : all[at];
  if (all.length < 2) return null;
  return (
    <div className="se-over">
      <div
        role="img"
        aria-label={`Searches by the ${daily ? "day" : "hour"}: ${formatCount(a.totals.searches)} in all, ${formatCount(a.totals.no_hits)} found nothing`}
        onPointerMove={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          look(Math.max(0, Math.min(all.length - 1, Math.floor(((e.clientX - r.left) / r.width) * all.length))));
        }}
        onPointerLeave={() => look(undefined)}
      >
        {all.map((b, i) => (
          <span key={b.at} data-at={i === at || undefined}>
            <i style={{ transform: `scaleY(${b.searches ? Math.max(0.03, b.searches / most) : 0})` }} />
            <i data-none="" style={{ transform: `scaleY(${b.no_hits / most})` }} />
          </span>
        ))}
      </div>
      <p>
        <span>{said(all[0].at)}</span>
        {p ? (
          <span role="status">
            {said(p.at)}: <b>{formatCount(p.searches)}</b> {p.searches === 1 ? "search" : "searches"}
            {p.no_hits > 0 && `, ${formatCount(p.no_hits)} found nothing`}
          </span>
        ) : (
          <span>{daily ? "By the day" : "By the hour"}</span>
        )}
        <span>Now</span>
      </p>
    </div>
  );
}

/** One thing people search for, and what to do about it. */
function One({ row: r, clicks, index, all, pin, close }: { row: QueryRow; clicks: boolean; index?: string; all: readonly string[]; pin: () => void; close: () => void }) {
  const { cluster: c, can, write } = useSearch();
  const { go } = usePageAddress();
  const [fixed, fix] = useState(false);
  const reason = because(r, clicks, fixed);
  const facts: (readonly [string, ReactNode])[] = [
    ["Searched for", times(r.searches)],
    ["Found nothing", r.no_hits ? (r.no_hits === r.searches ? "Every time" : times(r.no_hits)) : "Never"],
    ["Finds", r.avg_hits == null ? "" : `${formatCount(Math.round(r.avg_hits))} on average`],
    ["Picked", clicks && r.ctr != null && r.no_hits < r.searches ? `${share(r.ctr)}${r.avg_position ? `, at place ${r.avg_position.toFixed(1).replace(/\.0$/, "")}` : ""}` : ""],
    ["Takes", r.avg_latency_ms == null ? "" : `${r.avg_latency_ms.toFixed(1)} ms`],
  ];
  return (
    <Beside title={r.query} close={close}>
      {reason && <p className="ns-reason">{reason}</p>}
      {can.change &&
        (index ? (
          <Means word={r.query} index={index} also={r.no_hits < r.searches} finds={fix} />
        ) : (
          <div className="se-means">
            <span>To say what it means, choose the index people look in.</span>
            <div className="ns-doing">
              {all.slice(0, 6).map((i) => (
                <Button key={i} onClick={() => go({ index: i }, true)}>
                  {i}
                </Button>
              ))}
            </div>
          </div>
        ))}
      <dl className="ns-facts">
        {facts.map(
          ([k, v]) =>
            v && (
              <div key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </div>
            ),
        )}
      </dl>
      <div className="ns-doing">
        {can.manage && (
          <Button title="It's only written there. You run it" onClick={() => write(searchFor(index ?? all.join(","), r.query))}>
            <SquareTerminal />
            Write the search in Console
          </Button>
        )}
        {can.change && c.flavor === "elasticsearch" && (
          <Button onClick={pin}>
            <Pin />
            Put one result first
          </Button>
        )}
      </div>
    </Beside>
  );
}

type Done = { set: string; id: string; said: string; finds?: number; /** The list was made for it, and these follow it. */ fields?: string[] };
/** A word that means the same as something that's there. Saved in the list its searches read, and counted again. */
function Means({ word, index, also, finds }: { word: string; index: string; /** It finds something as it is. */ also: boolean; /** Told whether it does since something was saved here. */ finds: (now: boolean) => void }) {
  const { cluster: c } = useSearch();
  const { go } = usePageAddress();
  const made = useMade(c, index);
  const [text, type] = useState("");
  const [into, choose] = useState("");
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const [done, set] = useState<Done>();
  /** What was pressed is gone with its answer, so the focus goes to what took its place. */
  const pressed = useRef(false);
  const sets = useMemo(() => (made.value ? setsOf(made.value) : undefined), [made.value]);
  const to = into || sets?.[0];
  /** For an index without a list: what makes one and has its searches follow it. */
  const first = useMemo(() => (made.value && !to ? givingOf(index, made.value, index) : undefined), [made.value, to, index]);
  const at = `${pathOf(c.id)}/synonyms`;
  if (c.flavor === "opensearch") return <p className="ns-reason">OpenSearch keeps words that mean the same in the settings of {index}, so they&apos;re added there.</p>;
  if (!made.value)
    return c.status.state !== "loaded" ? (
      <Rouse>What it means can be saved while it&apos;s awake.</Rouse>
    ) : made.error ? (
      <p className="ns-reason" role="alert" data-bad="">
        {why(made.error)} <button onClick={() => void made.again()}>Try again</button>
      </p>
    ) : null;
  const run = async (act: () => Promise<unknown>) => {
    pressed.current = true;
    work(true);
    say("");
    try {
      await act();
    } catch (e) {
      say(why(e));
    }
    work(false);
  };
  /** A first list with this in it, and searches that follow it. All of it, or nothing. */
  const start = async (now: string, id: string, rule: string): Promise<Done> => {
    const taken = await engine<{ results: { synonyms_set: string }[] }>("GET", `${at}?size=1000`);
    const list = freeSet(index, taken.results.map((s) => s.synonyms_set));
    const giving = givingOf(index, now, list);
    if ("no" in giving) throw new Error(giving.no);
    const its = `${at}/${encodeURIComponent(list)}`;
    await engine("PUT", its, { synonyms_set: [{ id, synonyms: rule }] });
    try {
      await give(c.id, index, giving);
    } catch (e) {
      await engine("DELETE", its).catch(() => {});
      throw e;
    }
    return { set: list, id, said: meansSaid(word, text, also), fields: giving.fields };
  };
  const save = async () => {
    const rule = ruleOf(word, text);
    if (!rule) return;
    const id = `roll-${Date.now().toString(36)}`;
    // Somebody else may have given it a list by now.
    const now = to ? "" : (await esRaw(c.id, "GET", indexPath(index))).text;
    const list = to ?? setsOf(now)[0];
    const saved: Done = list ? { set: list, id, said: meansSaid(word, text, also) } : await start(now, id, rule);
    if (list) await engine("PUT", `${at}/${encodeURIComponent(list)}/${id}`, { synonyms: rule });
    if (!to) void made.again();
    set(saved);
    // It's saved whatever comes of this.
    const found = await engine<{ hits: { total: { value: number } } }>("POST", `${madePath(c.id, index)}/search`, countOf(word)).catch(() => undefined);
    set({ ...saved, finds: found?.hits.total.value });
    finds(!!found?.hits.total.value);
  };
  if (done)
    return (
      <div className="se-means" role="status">
        <span>
          {done.said} Saved in{" "}
          <button type="button" className="se-again" title="See all of it" onClick={() => go({ make: "words", item: `set:${done.set}` })}>
            {done.set}
          </button>
          {done.fields && `, a new list that ${inFields(done.fields)} follow`}.{" "}
          {done.finds === undefined ? "Searches use it from now on." : done.finds ? <b>{`It finds ${formatCount(done.finds)} now.`}</b> : `It still finds nothing: nothing in ${index} has what you typed.`}
        </span>
        <Button
          autoFocus
          title={done.fields && "Takes the words out again. The list stays, with nothing in it"}
          aria-disabled={busy}
          onClick={() =>
            !busy &&
            void run(async () => {
              await engine("DELETE", `${at}/${encodeURIComponent(done.set)}/${done.id}`);
              set(undefined);
              finds(false);
            })
          }
        >
          <Undo2 />
          {busy ? "Undoing" : "Undo"}
        </Button>
        {wrong && <p role="alert">{wrong}</p>}
      </div>
    );
  if (first && "no" in first) return <p className="ns-reason">{first.no}</p>;
  return (
    <form
      className="se-means"
      onSubmit={(e) => {
        e.preventDefault();
        void run(save);
      }}
    >
      <label>
        {also ? "It also means" : "It means"}
        <input className="ls-text" autoFocus={pressed.current} value={text} onChange={(e) => (type(e.target.value), say(""))} placeholder="Something you do have" autoComplete="off" />
      </label>
      {sets!.length > 1 && <Pick label="List" value={to!} onChange={choose} options={sets!.map((s) => [s, s] as const)} />}
      <Button type="submit" data-main disabled={busy || !ruleOf(word, text)}>
        {busy ? "Saving" : "Save"}
      </Button>
      <small>{to ? "Searches for one find the other too, at once. Commas between several." : `${index} has no list of synonyms yet. Saving makes one, and ${inFields(first!.fields)} follow it. Your documents stay as they are, and nothing stops meanwhile.`}</small>
      {wrong && <p role="alert">{wrong}</p>}
    </form>
  );
}

/** Of a branch that sleeps, inside a column. */
export function Rouse({ children }: { children: string }) {
  const { cluster: c, doing, wake } = useSearch();
  const now = doing[c.id];
  return (
    <div className="se-means">
      <span role={now?.failed ? "alert" : undefined}>{now?.failed ?? (c.spend_capped_at ? "It's stopped until its limit is raised." : children)}</span>
      {!c.spend_capped_at && (
        <Button disabled={!!now?.says} onClick={() => void wake(c)}>
          {now?.says ? "Waking" : now?.failed ? "Try again" : "Wake it"}
        </Button>
      )}
    </div>
  );
}
