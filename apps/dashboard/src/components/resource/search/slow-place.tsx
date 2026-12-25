import { useCallback, useMemo, useRef, useState, type KeyboardEvent, type ReactNode, type Ref } from "react";
import { Bell, ChevronDown, Eye, SquareTerminal } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { call } from "@/lib/roll-api";
import { searchApi } from "@/lib/search-api";
import type { MetricsRange, SearchMetrics, SearchSlowLog, SlowLogLine } from "@/lib/search-performance";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { CopyButton } from "../copy";
import { Again } from "../nosql/again";
import { when } from "../nosql/moment";
import { took } from "../nosql/ran";
import { AskAdmins } from "../people";
import { Pick } from "../settings";
import { Button, Heard } from "../states";
import { BranchMenu } from "./branch-menu";
import { engine, madePath, markOf, pathOf, useIndexes, useMade, useRecorded, useSearch, why } from "./data";
import { IndexList } from "./index-list";
import { gathered, inOrder } from "./indexes";
import { tokensOf } from "./requests";
import { Rouse } from "./searches-place";
import { again as askAgain, because, kindsOf, limitOf, limitTo, lineOf, RANGES, slowOf, type Kind, type Slow } from "./slow";
import { slowUnsaid } from "./unsaid";
import "../nosql/tables.css";
import "../nosql/activity.css";
import "./indexes.css";
import "./searches.css";
import "./slow.css";

const DOES = { query: "Searches in", fetch: "Fetching results from", index: "Writes to" } as const;
const ONCE = { query: "A search in", fetch: "Fetching results from", index: "A write to" } as const;
const nameOf = (s: Slow) => `${(s.each.length === 1 ? ONCE : DOES)[s.phase]} ${s.index}`;

/**
 * What took long in a branch, by what's asked for. How often and how long is there for everybody and
 * wakes nothing: roll keeps it. What was searched for or written is read when somebody presses for it, is
 * recorded as opened, and lives in here.
 */
export function SlowSearches() {
  const recorded = useRecorded();
  const { cluster: c, can } = useSearch();
  const { asked, go } = usePageAddress();
  const path = `${pathOf(c.id)}/slowlog?text=false`;
  const heard = useKnown<SearchSlowLog>(path, { every: 60_000, read: async () => slowUnsaid(await call<SearchSlowLog>("GET", path)) });
  const [opened, open] = useState<{ of: string; lines: SlowLogLine[] }>();
  const [asking, ask] = useState(false);
  const [refused, refuse] = useState<{ of: string; why: string }>();
  const [one, pick] = useState("");
  const latest = useRef(c.id);
  latest.current = c.id;
  const lines = heard.value?.entries ?? [];
  const shown = opened?.of === c.id ? opened.lines : undefined;
  const slow = useMemo(() => slowOf(shown ?? lines, asked.index), [shown, heard.value, asked.index]);
  const among = useMemo(() => [...new Set([...lines.map((l) => String(l["elasticsearch.index.name"])), ...(asked.index ? [asked.index] : [])])].sort(), [heard.value, asked.index]);
  const picked = one ? slow.find((s) => s.each.some((o) => o.id === one)) : undefined;
  const no = refused?.of === c.id ? refused.why : "";

  const read = async () => {
    ask(true);
    refuse(undefined);
    try {
      const a = await searchApi.slowlog(c.id);
      if (latest.current === c.id) {
        if ((a as { text_hidden?: boolean }).text_hidden) refuse({ of: c.id, why: "Your role can't see what they say." });
        else open({ of: c.id, lines: a.entries });
      }
    } catch (e) {
      if (latest.current === c.id) refuse({ of: c.id, why: why(e) });
    }
    ask(false);
  };
  return (
    <div className="ns-place">
      <PlaceTools
        of={
          <>
            <BranchMenu />
            {among.length > 1 && <Pick plain label="Index" value={asked.index ?? ""} onChange={(index) => (pick(""), go({ index: index || null }, true))} options={[["", "Every index"], ...among.map((i) => [i, i] as const)]} />}
          </>
        }
      >
        {!!lines.length && !shown && !can.contents && (
          <span className="ns-says ns-onlyadmins">
            Only people who may open what&apos;s stored see their text. <AskAdmins environment={markOf(c)} />
          </span>
        )}
        {shown && recorded && <span className="ns-says ns-onlyadmins">Opening the text is recorded</span>}
        <Again at={heard.at} read={() => Promise.all([heard.again(), shown && read()])} />
      </PlaceTools>
      <div className="ns-split">
        <div className="ns-acts" onKeyDown={step}>
          <Heard of={heard} what="what was slow">
            {(a) => (
              <>
                <Slowest all={slow} text={!!shown} item={picked} most={a.entries.length >= a.max_entries ? a.max_entries : 0} open={(s) => pick(s === picked ? "" : s.id)}>
                  {!!lines.length && !shown && can.contents && (
                    <button className="rp-place ns-eye" title={recorded} disabled={asking} onClick={() => void read()}>
                      <Eye />
                      {asking ? "Reading" : no ? "Try again" : "Show the text"}
                    </button>
                  )}
                  {no && (
                    <span role="alert" data-bad="">
                      {no}
                    </span>
                  )}
                </Slowest>
                <Limits />
                <Asked />
              </>
            )}
          </Heard>
        </div>
        {picked && <One key={picked.id} slow={picked} text={!!shown} asking={asking} read={() => void read()} close={() => pick("")} />}
      </div>
    </div>
  );
}

/** Up and down go from one to the next. */
function step(e: KeyboardEvent<HTMLElement>) {
  const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  const all = by ? [...e.currentTarget.querySelectorAll<HTMLElement>(".ns-slow")] : [];
  const at = all.indexOf(e.target as HTMLElement);
  if (at < 0 || !all[at + by!]) return;
  e.preventDefault();
  all[at + by!].focus();
}

const Text = ({ children }: { children: string }) => (
  <code className="ns-cqltext">
    {tokensOf(children).map((t) => (
      <span key={t.from} data-kind={t.kind === "plain" ? undefined : t.kind}>
        {t.text}
      </span>
    ))}
  </code>
);
/** On one line what it looks for stands out, and what it's made of stands back. */
const InOne = ({ fetch, children }: { fetch: boolean; children: string }) => (
  <code className="ns-cqltext se-inone">
    {fetch && <em>Fetching results: </em>}
    {children.split(/("(?:\\.|[^"\\])*"|(?<![\w.])-?\d+(?:\.\d+)?\b)/).map((t, i) => (i % 2 ? <b key={i}>{t}</b> : t))}
  </code>
);
const textOf = (s: Slow) => s.each.find((o) => o.id === s.id)!.source;

/** Drawn at once. The slowest are first, so the rest is rarely looked for. */
const DRAWN = 50;
function Slowest({ all, text, item, most, open, children }: { all: readonly Slow[]; text: boolean; item?: Slow; /** Only so many are kept, and there are that many. */ most: number; open: (s: Slow) => void; /** Beside its name. */ children?: ReactNode }) {
  const [every, show] = useState(false);
  return (
    <section>
      <header className="ns-slowhead">
        <div className="se-named">
          <h2>Slowest</h2>
          {children}
        </div>
        {all.length > 0 && ["Times", "Longest", "Last"].map((c) => <small key={c}>{c}</small>)}
      </header>
      {(every ? all : all.slice(0, DRAWN)).map((s) => {
        const says = text ? textOf(s) : "";
        return (
          <button key={s.id} className="ns-slow" aria-expanded={s === item} title={nameOf(s)} onClick={() => open(s)}>
            {says && s.phase !== "index" ? <InOne fetch={s.phase === "fetch"}>{lineOf(says)}</InOne> : <em>{nameOf(s)}</em>}
            <span>{formatCount(s.each.length)}</span>
            <span>{took(s.longest)}</span>
            <span>{when(s.last)}</span>
          </button>
        );
      })}
      {all.length > DRAWN && !every && (
        <button className="rp-place" onClick={() => show(true)}>
          Show {all.length - DRAWN} more
        </button>
      )}
      {!all.length && <p>Nothing was slow. It&apos;s written down for an index that has a limit below.</p>}
      {most > 0 && <p>The last {formatCount(most)} are kept.</p>}
    </section>
  );
}

const OFF = -1;
const LIMITS = [100, 250, 500, 1000, 2000, 5000];
const spoken = (ms: number) => (ms === OFF ? "Off" : ms === 0 ? "Every one" : `Over ${ms < 1000 ? `${ms} ms` : ms === 1000 ? "1 second" : `${ms / 1000} seconds`}`);
/** From when on something counts as slow. It's a setting of each index. */
function Limits() {
  const { cluster: c, can, write } = useSearch();
  const { asked } = usePageAddress();
  const { value } = useIndexes(c);
  const all = useMemo(() => inOrder(gathered(value ?? []).filter((h) => !h.system), "size"), [value]);
  const [chosen, choose] = useState("");
  const [picking, show] = useState(false);
  const h = all.find((h) => h.name === (chosen || asked.index)) ?? all[0];
  const made = useMade(c, h?.name);
  /** What's being saved, shown at once. */
  const [now, set] = useState<{ kind: Kind; ms: number }>();
  const [wrong, say] = useState("");
  if (c.status.state !== "loaded" && !made.value)
    return (
      <Section name="What counts as slow">
        <div className="se-asleep">
          <Rouse>Each index has its own limit, which can be read and changed while it&apos;s awake.</Rouse>
        </div>
      </Section>
    );
  if (!h) return null;
  const change = async (kind: Kind, ms: number) => {
    set({ kind, ms });
    say("");
    try {
      await engine("PUT", `${madePath(c.id, h.name)}/settings`, limitTo(kind, ms === OFF ? undefined : ms));
      await made.again();
    } catch (e) {
      say(why(e));
    }
    set(undefined);
  };
  const one = (kind: Kind, name: string) => {
    const ms = now?.kind === kind ? now.ms : made.value ? (limitOf(made.value, kind) ?? OFF) : undefined;
    return (
      <div className="se-limit">
        <span>{name}</span>
        {ms === undefined ? <b /> : can.change ? <Pick label={`${name} in ${h.name}`} value={ms} onChange={(v) => void change(kind, v)} options={[OFF, ...[...new Set([...LIMITS, ...(ms === OFF ? [] : [ms])])].sort((a, b) => a - b)].map((v) => [v, spoken(v)] as const)} /> : <b>{spoken(ms)}</b>}
      </div>
    );
  };
  return (
    <Section name="What counts as slow">
      <div className="se-limits">
        <Popover open={picking} onOpenChange={show}>
          <PopoverTrigger className="ls-pick" aria-label={`Index ${h.name}`} disabled={all.length < 2}>
            {h.name}
            {all.length > 1 && <ChevronDown />}
          </PopoverTrigger>
          <PopoverPopup align="start" className="ns-pick ns-pick-table">
            <IndexList small indexes={all} value={h} pick={(to) => (show(false), say(""), choose(to.name))} />
          </PopoverPopup>
        </Popover>
        {one("search", "Searches")}
        {one("write", "Writes")}
        {all.length > 1 && can.manage && can.contents && (
          <button className="rp-place se-also" title="It's only written there. You run it" onClick={() => write(`PUT /*/_settings\n${JSON.stringify(Object.fromEntries(Object.entries({ ...limitTo("search", 500), ...limitTo("write", 500) }).filter(([, v]) => v)), null, 2)}\n`)}>
            <SquareTerminal />
            Set it for every index in Console
          </button>
        )}
      </div>
      {(wrong || made.error) && (
        <p className="se-wrong" role="alert">
          {wrong || why(made.error)}
        </p>
      )}
      <p>What takes longer is written down with what it asked for, or with the document.</p>
    </Section>
  );
}
const Section = ({ name, more, at, children }: { name: string; more?: ReactNode; at?: Ref<HTMLElement>; children: ReactNode }) => (
  <section ref={at}>
    <header>
      <h2>{name}</h2>
      {more}
    </header>
    {children}
  </section>
);

/** All requests, slow or not, and what it couldn't or wouldn't answer. */
function Asked() {
  const { cluster: c, can } = useSearch();
  const { asked, go } = usePageAddress();
  const range: MetricsRange = RANGES.find(([r]) => r === asked.range)?.[0] ?? "24h";
  const heard = useKnown<SearchMetrics>(`${pathOf(c.id)}/metrics?range=${range}`, { every: 60_000 });
  const rows = heard.value ? kindsOf(heard.value) : [];
  const sum = (key: "4xx" | "5xx" | "rejected") => rows.reduce((n, [, k]) => n + k[key], 0);
  const ms = (v: number | null) => (v === null ? "" : took(v));
  const count = (n: number) => (n ? formatCount(n) : <i>0</i>);
  /** Whoever came for these sees them, not what was slow above them. Once, when they're there. */
  const came = asked.item === "requests" && !!heard.value;
  const at = useCallback((e: HTMLElement | null) => void (came && e?.scrollIntoView({ block: "start" })), [came]);
  return (
    <Section at={at} name="All requests" more={<Pick plain label="How long" value={range} onChange={(range) => go({ range }, true)} options={RANGES} />}>
      <Heard of={heard} what="what it was asked">
        {() =>
          rows.length ? (
            <>
              <div className="se-asked scroll-fade-x">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">
                        <span className="sr-only">What</span>
                      </th>
                      <th scope="col">Requests</th>
                      <th scope="col" title="Half of them took less (p50)">
                        Typical
                      </th>
                      <th scope="col" title="One in a hundred took longer (p99)">
                        Slowest 1%
                      </th>
                      <th scope="col" title="Asked for in a way it doesn't take, or for something that isn't there (4xx)">
                        Bad requests
                      </th>
                      <th scope="col" title="It couldn't answer (5xx)">
                        Errors
                      </th>
                      <th scope="col" title="Told to try again (429)">
                        Rejected
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map(([name, k]) => (
                      <tr key={name}>
                        <th scope="row">{name}</th>
                        <td>{formatCount(k.requests)}</td>
                        <td>{ms(k.p50_ms)}</td>
                        <td>{ms(k.p99_ms)}</td>
                        <td>{count(k["4xx"])}</td>
                        <td data-bad={k["5xx"] > 0 || undefined}>{count(k["5xx"])}</td>
                        <td>{count(k.rejected)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              {sum("rejected") > 0 && (
                <p>
                  {`Rejected: more came at once than it takes, which is ${formatCount(c.max_in_flight)} requests, or a key went over its own limit. Most clients try again by themselves.`}{" "}
                  <button className="ns-follow" onClick={() => go({ place: "settings", item: "limits" })}>
                    {can.manage ? "Let it take more" : "See its limits"}
                  </button>
                </p>
              )}
              {sum("4xx") > 0 && <p>Bad requests: asked in a way it doesn&apos;t take, or for something that isn&apos;t there. Whoever asked got the reason with the answer, so it stands in your app&apos;s own log. It isn&apos;t kept here.</p>}
              {sum("5xx") > 0 && <p>Errors: it couldn&apos;t answer, and the request isn&apos;t the reason.</p>}
            </>
          ) : (
            <p>Nobody asked it anything in this time.</p>
          )
        }
      </Heard>
      <button className="rp-place se-also" onClick={() => go({ place: "settings", item: "alerts" })}>
        <Bell />
        Be told when it gets slow
      </button>
    </Section>
  );
}

/** One of them: why, how often, and what to do with it. */
function One({ slow: s, text, asking, read, close }: { slow: Slow; text: boolean; asking: boolean; read: () => void; close: () => void }) {
  const recorded = useRecorded();
  const { cluster: c, can, write } = useSearch();
  const { go } = usePageAddress();
  const longest = s.each.find((o) => o.id === s.id)!;
  const pretty = useMemo(() => {
    try {
      return JSON.stringify(JSON.parse(longest.source), null, 2);
    } catch {
      return longest.source;
    }
  }, [longest.source]);
  const reason = because(s.phase, longest.source);
  const back = text ? askAgain(s, longest) : undefined;
  const cut = text && !!longest.source && !back;
  const froms = [...new Set(s.each.map((o) => o.from).filter(Boolean))];
  const facts: (readonly [string, ReactNode])[] = [
    ["Index", <button key="i" className="ns-follow" onClick={() => go({ place: "indexes", index: s.index })}>{s.index}</button>],
    [s.phase === "index" ? "" : "Found", /^\d+$/.test(longest.finds) ? formatCount(Number(longest.finds)) : longest.finds],
    ["Asked by", froms.slice(0, 4).join(", ")],
    ["Document", longest.doc],
  ];
  return (
    <Beside title={s.each.length === 1 ? `Took ${took(s.longest)}` : `Up to ${took(s.longest)}`} label={nameOf(s)} close={close}>
      {text && pretty ? (
        <pre className="ns-whole">
          <Text>{pretty}</Text>
        </pre>
      ) : (
        !text && <p className="ns-reason">{can.contents ? `${s.phase === "index" ? "The document" : "What it looked for"} is read when you ask for it${recorded ? ", and that's recorded" : ""}.` : <>Only people who may open what&apos;s stored see its text. <AskAdmins environment={markOf(c)} /></>}</p>
      )}
      {cut && <p className="ns-reason">Only its beginning is kept, so it can&apos;t be asked again from here.</p>}
      {reason && <p className="ns-reason">{reason}</p>}
      <div className="ns-doing">
        {can.contents && !text && (
          <Button disabled={asking} onClick={read}>
            <Eye />
            {asking ? "Reading" : "Show the text"}
          </Button>
        )}
        {back && (
          <Button title="It's only written there. You run it" onClick={() => write(back)}>
            <SquareTerminal />
            {s.phase === "index" ? "Look at it in Console" : "Write it in Console"}
          </Button>
        )}
        {text && pretty && <CopyButton label="Copy" text={pretty} />}
      </div>
      <dl className="ns-facts">
        {facts.map(
          ([k, v]) =>
            k &&
            v && (
              <div key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </div>
            ),
        )}
      </dl>
      <section>
        <h3>{s.each.length === 1 ? "When" : `Slow ${formatCount(s.each.length)} times`}</h3>
        <ul className="ns-times">
          {s.each.slice(0, 12).map((o) => (
            <li key={o.id}>
              {when(o.at)}
              <span>{took(o.ms)}</span>
            </li>
          ))}
        </ul>
        {s.each.length > 12 && <p>{`${formatCount(s.each.length - 12)} earlier ones`}</p>}
      </section>
    </Beside>
  );
}
