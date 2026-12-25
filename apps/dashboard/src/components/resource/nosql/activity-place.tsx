import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Eye, Power, SquareTerminal } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { nosqlApi } from "@/lib/nosql-api";
import { formatBytes } from "@/lib/roll-api";
import { PlaceTools } from "../named";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { Button, Heard, Lost } from "../states";
import { because, clientsOf, slowOf, textsOf, warningsOf, type Client, type Slow, type Texts, type Warning } from "./activity";
import { Again } from "./again";
import { BranchMenu } from "./branch-menu";
import { tokens } from "./cql-words";
import { calledIn, useActivity, useNosql, useRecorded, why } from "./data";
import { when } from "./moment";
import { took } from "./ran";
import "./activity.css";

type Opened = { of: string; texts: Texts; warnings: Warning[] };

/**
 * Who is connected to a branch, and what was slow or warned about. What the statements say is only read
 * when somebody presses for it: that's recorded, and it lives in here.
 */
export function Activity() {
  const recorded = useRecorded();
  const { db, all, doing, wake } = useNosql();
  const { can } = useOpenCard();
  const { asked, go } = usePageAddress();
  const heard = useActivity(db.id, db.connections > 0);
  const [opened, open] = useState<Opened | null>(null);
  const [asking, ask] = useState(false);
  const [refused, refuse] = useState("");
  const latest = useRef(db.id);
  latest.current = db.id;
  useEffect(() => refuse(""), [db.id]);
  const shown = opened?.of === db.id ? opened : null;
  const awake = heard.value ? heard.value.state === "running" : db.state === "running";
  const slow = useMemo(() => slowOf(heard.value?.slow_queries ?? [], shown?.texts), [heard.value, shown]);
  const clients = useMemo(() => clientsOf(heard.value?.clients ?? []), [heard.value]);
  const warnings = useMemo(() => warningsOf(heard.value?.warnings ?? []), [heard.value]);
  const one = asked.item ? slow.find((s) => s.each.some((o) => o.id === asked.item)) : undefined;

  const read = async () => {
    ask(true);
    refuse("");
    try {
      const a = await nosqlApi.activity(db.id);
      if (latest.current === db.id) {
        if (a.text_hidden) refuse("Your role can't see what they say.");
        else open({ of: db.id, texts: textsOf(a), warnings: warningsOf(a.warnings) });
      }
    } catch (e) {
      if (latest.current === db.id) refuse(`Couldn't read their text. ${why(e)}`);
    }
    ask(false);
  };
  const said = slow.length + warnings.length > 0;
  const now = doing[db.id];
  const name = calledIn(all, db);
  const pick = (s: Slow) => go({ item: s === one ? null : s.id }, true);
  return (
    <div className="ns-place">
      <PlaceTools of={<BranchMenu />}>
        {refused && (
          <span className="ns-says" role="alert" data-bad="">
            {refused}
          </span>
        )}
        {said &&
          !shown &&
          (can.contents ? (
            <button className="rp-place ns-eye" title={`Reads what the statements say, with their values${recorded ? ". It's recorded" : ""}`} disabled={asking} onClick={() => void read()}>
              <Eye />
              {asking ? "Reading" : refused ? "Try again" : "Show the text"}
            </button>
          ) : (
            <span className="ns-says ns-onlyadmins">
              Their values are hidden from you. <AskAdmins />
            </span>
          ))}
        {shown && recorded && <span className="ns-says ns-onlyadmins">Opening the text is recorded</span>}
        <Again at={heard.at} read={() => Promise.all([heard.again(), shown && read()])} />
      </PlaceTools>
      {asked.item && !one && heard.value && <Lost clear={() => go({ item: null }, true)}>{awake ? "That query isn't among the slow ones any more." : `${name} is asleep, so its slow queries can't be read.`}</Lost>}
      <div className="ns-split">
        <div className="ns-acts" onKeyDown={step}>
          <Heard of={heard} what="what it's doing">
            {(a) => (
              <>
                {!awake && (
                  <div className="ns-quiet">
                    <p>{now?.failed ?? `${name} is asleep, so nobody is connected. What was slow can be read once it's awake.`}</p>
                    <Button disabled={!!now?.says} onClick={() => void wake(db).then(heard.again)}>
                      <Power />
                      {now?.says ? "Waking" : now?.failed ? "Try again" : `Wake ${name}`}
                    </Button>
                  </div>
                )}
                {awake && (
                  <>
                    {db.dialect === "scylla" && <Slowest all={slow} texts={shown?.texts} open={pick} item={one} />}
                    <Connected all={clients} />
                    <Warnings all={warnings} texts={shown?.warnings} />
                  </>
                )}
                <section>
                  <header>
                    <h2>In all</h2>
                    <small>Since its server last started</small>
                  </header>
                  <dl className="ns-figures">
                    {(
                      [
                        ["Requests", formatCount(a.metrics.requests)],
                        ["Failed", formatCount(a.metrics.errors)],
                        ["Received", formatBytes(a.metrics.bytes_in)],
                        ["Sent", formatBytes(a.metrics.bytes_out)],
                        ["Connections made", formatCount(a.metrics.connections_total)],
                        ["Woke", `${formatCount(a.metrics.loads)} ${a.metrics.loads === 1 ? "time" : "times"}`],
                      ] as const
                    ).map(([k, v]) => (
                      <div key={k}>
                        <dt>{k}</dt>
                        <dd>{v}</dd>
                      </div>
                    ))}
                  </dl>
                </section>
              </>
            )}
          </Heard>
        </div>
        {one && <One key={one.id} slow={one} texts={shown?.texts} asking={asking} read={() => void read()} close={() => go({ item: null }, true)} />}
      </div>
    </div>
  );
}

/** Up and down go from one slow query to the next. */
function step(e: KeyboardEvent<HTMLElement>) {
  const by = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (!by) return;
  const all = [...e.currentTarget.querySelectorAll<HTMLElement>("[data-query]")];
  const next = all[all.indexOf(e.target as HTMLElement) + by];
  if (!next || !all.includes(e.target as HTMLElement)) return;
  e.preventDefault();
  next.focus();
}

function Statement({ cql }: { cql: string }) {
  return (
    <code className="ns-cqltext">
      {tokens(cql).map((t) => (
        <span key={t.from} data-kind={t.kind === "plain" ? undefined : t.kind}>
          {t.text}
        </span>
      ))}
    </code>
  );
}

function Connected({ all }: { all: readonly Client[] }) {
  const [every, show] = useState(false);
  const open = all.reduce((n, c) => n + c.open, 0);
  return (
    <section>
      <header>
        <h2>Connected now</h2>
        {open > 0 && <small>{`${formatCount(open)} ${open === 1 ? "connection" : "connections"}`}</small>}
      </header>
      {(every ? all : all.slice(0, 8)).map((c, i) => (
        <div key={i} className="ns-client">
          <span>
            <strong>{c.driver || "A driver that doesn't say its name"}</strong> {c.version}
          </span>
          <small>
            {[c.user && `as ${c.user}`, c.from && `from ${c.from}`, c.keyspaces.length > 0 && `in ${c.keyspaces.join(", ")}`].filter(Boolean).join(" · ")}
            {c.bare && <b title="Its connection has no TLS, so what it reads and writes can be read on the way"> · not encrypted</b>}
          </small>
          <em>{c.open}</em>
        </div>
      ))}
      {!all.length && <p>Nobody at the moment</p>}
      {all.length > 8 && !every && (
        <button className="rp-place" onClick={() => show(true)}>
          Show {all.length - 8} more
        </button>
      )}
    </section>
  );
}

const nameOf = (s: Slow) => (s.tables.length ? `${s.each.length === 1 ? "A query" : "Queries"} on ${s.tables.join(" and ")}` : "A query");
function Slowest({ all, texts, item, open }: { all: readonly Slow[]; texts?: Texts; item?: Slow; open: (s: Slow) => void }) {
  return (
    <section>
      <header className="ns-slowhead">
        <h2>Slow queries</h2>
        {all.length > 0 && ["Times", "Longest", "Last"].map((c) => <small key={c}>{c}</small>)}
      </header>
      {all.map((s) => {
        const cql = texts?.get(s.id)?.cql || s.shape;
        return (
          <button key={s.id} data-query className="ns-slow" aria-expanded={s === item} onClick={() => open(s)}>
            {cql ? <Statement cql={cql} /> : <em>{nameOf(s)}</em>}
            <span>{formatCount(s.each.length)}</span>
            <span>{took(s.longest)}</span>
            <span>{when(s.last)}</span>
          </button>
        );
      })}
      {!all.length && <p>None written down. ScyllaDB writes them down while its slow query log is on, for a day.</p>}
    </section>
  );
}

function Warnings({ all, texts }: { all: readonly Warning[]; texts?: readonly Warning[] }) {
  if (!all.length)
    return (
      <section>
        <header>
          <h2>Warnings</h2>
        </header>
        <p>None. A batch that&apos;s too large or a read across many deleted rows would show here.</p>
      </section>
    );
  return (
    <section>
      <header>
        <h2>Warnings</h2>
        <small>{all.length < 100 ? formatCount(all.length) : "The last 100"}</small>
      </header>
      {texts ? (
        texts.map((w, i) => (
          <div key={i} className="ns-warning">
            <p>{w.says}</p>
            <Statement cql={w.statement} />
            <small>{[when(w.at), w.user && `as ${w.user}`].filter(Boolean).join(" · ")}</small>
          </div>
        ))
      ) : (
        <p>{all.length === 1 ? `One, on ${when(all[0].at)}. Its text can have values in it.` : `The last one on ${when(all[0].at)}. Their text can have values in it.`}</p>
      )}
    </section>
  );
}

/** One slow statement: why, how often, and what to do with it. */
function One({ slow: s, texts, asking, read, close }: { slow: Slow; texts?: Texts; asking: boolean; read: () => void; close: () => void }) {
  const recorded = useRecorded();
  const { write } = useNosql();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const text = texts?.get(s.id);
  const cql = text?.cql || s.shape;
  const reason = because(cql);
  const [first] = s.each;
  const facts: (readonly [string, ReactNode])[] = [
    [s.tables.length === 1 ? "Table" : "Tables", s.tables.map((t) => <button key={t} className="ns-follow" onClick={() => go({ place: "tables", table: t, item: null })}>{t}</button>)],
    ["As", new Set(s.each.map((o) => o.user)).size === 1 ? first.user : `${first.user} and others`],
    ["From", [...new Set(s.each.map((o) => o.from).filter(Boolean))].slice(0, 4).join(", ")],
  ];
  return (
    <Beside title={s.each.length === 1 ? `Took ${took(s.longest)}` : `Up to ${took(s.longest)}`} close={close}>
      {cql ? (
        <pre className="ns-whole">
          <Statement cql={cql} />
        </pre>
      ) : (
        <p className="ns-reason">{can.contents ? `What it says is read when you ask for it${recorded ? ", and that's recorded" : ""}.` : <>What it says is hidden from you. <AskAdmins /></>}</p>
      )}
      {!!text?.values.length && (
        <ol className="ns-values" aria-label="Its values">
          {text.values.map((v, i) => (
            <li key={i}>{v}</li>
          ))}
        </ol>
      )}
      {reason && <p className="ns-reason">{reason}</p>}
      <div className="ns-doing">
        {can.contents && !text && (
          <Button disabled={asking} onClick={read}>
            <Eye />
            {asking ? "Reading" : cql ? "Show its values" : "Show what it says"}
          </Button>
        )}
        {can.contents && text?.cql && (
          <Button title="It's only written there. You run it" onClick={() => write(`${text.cql.replace(/;?\s*$/, "")};`)}>
            <SquareTerminal />
            Write it in CQL
          </Button>
        )}
      </div>
      <dl className="ns-facts">
        {facts.map(([k, v]) => v && (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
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
        {s.each.length > 12 && <p>{`${s.each.length - 12} earlier ones`}</p>}
      </section>
    </Beside>
  );
}
