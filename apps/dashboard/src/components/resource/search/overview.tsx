import { useMemo, useRef, useState, type CSSProperties } from "react";
import { ChevronRight, Eye, MessageCircleQuestionMark, Power } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { useDraft } from "@/lib/drafts";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, sizeOf, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { Again } from "../doing";
import { none, numbersAhead, useNumbers, useSpend, useUsual, useWindow } from "../numbers";
import { AskAdmins } from "../people";
import { usePaced, type Pace } from "../pace";
import { money, Spend } from "../spend";
import { lasted } from "../trace";
import { BranchMenu } from "./branch-menu";
import { First } from "./connect";
import { calledIn, markOf, ownOf, pathOf, useIndexes, useMetrics, useMonth, useRecorded, useSearch, useTyped, useWords, why } from "./data";
import { documents } from "./index-list";
import { families, gathered, isFamily, theOne } from "./indexes";

/** Refused or broken. Finding nothing isn't one of them. */
const failed = (n: number) => `${formatCount(n)} ${n === 1 ? "error" : "errors"}`;
const rates: readonly Pace[] = [
  { key: "searches", name: "Searches", wrong: { key: "search_errors", counted: true, say: failed } },
  { key: "writes", name: "Writes", wrong: { key: "write_errors", counted: true, say: failed } },
];
const latency: Reading = { key: "latency_p95_ms", name: "Latency p95", ...as.ms, also: { key: "latency_p99_ms", name: "p99" } };
const stored: Reading = { key: "stored_bytes", name: "Stored", ...as.bytes };
const parts = { memory: "Awake", requests: "Searches and writes", inference: "Models", stored: "Stored" };
export const share = (part: number) => (part > 0 && part < 0.001 ? "less than 0.1%" : `${+(part * 100).toFixed(part < 0.1 ? 1 : 0)}%`);

export function Overview() {
  const { cluster: c, all } = useSearch();
  const { asked, go } = usePageAddress();
  const at = pathOf(c.id);
  const usual = useUsual(at, c.created_at);
  const window = useWindow(asked, usual);
  const own = useNumbers(at, window);
  const counted = own.value !== none;
  const older = useMetrics(c, window.range, !counted);
  /** Beside what's open in the chart, which says how many. */
  const numbers = own.value === none ? older.value : own.value;
  const totals = numbers?.totals;
  const paced = usePaced(numbers, rates);
  const readings = useMemo(() => [paced[0]!, latency, paced[1]!], [paced]);
  const failures = asked.metric === "writes" ? totals?.write_errors : asked.metric && asked.metric !== "searches" ? 0 : totals?.search_errors;
  const bill = useSpend(at, asked.month);
  const marks = useDeployMarks();
  const spent: Follow = useRef(() => {});
  const size = useMemo(() => ({ ...stored, now: c.stored_bytes }), [c.stored_bytes]);
  const costs = bill.value !== none && (!bill.value || bill.value.metered);

  if (all.length === 1 && !ownOf(c).indexes && !c.stored_bytes)
    return (
      <div className="ns-overview">
        <First />
      </div>
    );
  return (
    <div className="ns-overview">
      <div className="ns-controls">
        <BranchMenu />
        <AskIt />
        <Says />
        {asked.metric?.startsWith("latency") && (
          <button className="rp-place" onClick={() => go({ place: "slow" })}>
            What was slow
          </button>
        )}
        {!!failures && (
          <button className="rp-place" onClick={() => go({ place: "slow", item: "requests", range: window.range === "1h" ? "1h" : /^(6h|24h)$/.test(window.range) ? null : "14d" })}>
            What went wrong
          </button>
        )}
        <Ranges
          {...window}
          to={counted ? window.to : undefined}
          most={counted ? undefined : "7d"}
          since={c.created_at}
          ahead={(range) => counted && numbersAhead(at, { range })}
          pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === usual ? null : range }) })}
        />
      </div>
      <Chart
        key={c.id}
        of={counted ? own : older}
        readings={readings}
        below={size}
        metric={asked.metric}
        pick={(metric) => go({ metric }, true)}
        to={counted ? window.to : undefined}
        at={counted ? window.at : undefined}
        since={c.created_at}
        runs={c.status.state === "loaded"}
        marks={marks}
        follow={spent}
      />
      {!counted && <Figures />}
      <div className="ns-bottom se-bottom">
        <Nothing />
        <Indexes />
        {!costs ? (
          <Month />
        ) : (
          <Spend
            bill={bill.value && bill.value !== none && bill.value.metered ? bill.value : undefined}
            month={asked.month}
            late={bill.error ? bill.again : undefined}
            of={all.length > 1 ? `Only ${calledIn(all, c)}` : ""}
            parts={parts}
            since={c.created_at}
            pick={(month) => go({ month }, true)}
            follow={spent}
          />
        )}
      </div>
    </div>
  );
}

/**
 * Questions to its documents, for whoever may ask them. Whether a model is set up isn't asked here: that goes through
 * the engine's own requests, and each of those is written down as something opened. The page behind it says it.
 */
function AskIt() {
  const { cluster: c, can } = useSearch();
  const { go } = usePageAddress();
  const indexes = useIndexes(c).value;
  if (c.flavor !== "elasticsearch" || c.status.state !== "loaded" || !can.manage || !can.contents || !gathered(indexes ?? []).some((h) => !h.system && h.docs)) return null;
  return (
    <button className="rp-place se-offer" onClick={() => go({ place: "tools", item: "chat", index: theOne(indexes) })}>
      <MessageCircleQuestionMark />
      Ask it
    </button>
  );
}

/** What isn't as usual about this one, in a few words. */
function Says() {
  const { cluster: c, doing } = useSearch();
  const now = doing[c.id];
  // Asleep with nothing known of it, the list of indexes says it, beside the button that wakes it.
  const there = useIndexes(c).value || c.status.state === "loaded";
  const left = c.expires_at && c.expires_at - Date.now() / 1000;
  if (now?.failed && there)
    return (
      <p className="ns-says" role="alert" data-bad="">
        {now.failed} <Again of={now} />
      </p>
    );
  if (!left) return null;
  return <p className="ns-says">{left > 0 ? `Deleted in ${lasted(left)}` : "About to be deleted"}</p>;
}

/** What it holds, where the chart has nothing of it. */
function Figures() {
  const { cluster: c } = useSearch();
  const { docs } = ownOf(c);
  const facts = [
    ["Stored", sizeOf(c.stored_bytes).join(" ")],
    ["Documents", formatCount(docs)],
    ["Requests now", `${formatCount(c.status.in_flight ?? 0)} of ${c.max_in_flight}`],
    ["Sleeps after", c.idle_timeout_s ? lasted(c.idle_timeout_s) : "Never"],
    ["Goes back", c.history_window_s ? lasted(c.history_window_s) : "Off"],
  ];
  return (
    <dl className="ns-figures">
      {facts.map(([name, value]) => (
        <div key={name}>
          <dt>{name}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** What this month cost so far, where there's no bill by the day. */
function Month() {
  const { cluster } = useSearch();
  const { value, error, again } = useMonth(cluster.id, true);
  const c = value?.cost;
  return (
    <section className="ns-month" aria-label="What it costs">
      <h2>This month so far</h2>
      {c && (
        <>
          <strong>{money(c.total_usd).replace(/^l/, "L")}</strong>
          <dl>
            {Object.entries({ Awake: c.memory_usd, "Searches and writes": c.requests_usd + (c.request_cpu_usd ?? 0), Models: c.inference_usd, Stored: c.storage_usd }).map(
              ([name, usd]) =>
                (usd > 0 || name !== "Models") && (
                  <div key={name}>
                    <dt>{name}</dt>
                    <dd>{money(usd)}</dd>
                  </div>
                ),
            )}
          </dl>
        </>
      )}
      {!c && error && (
        <p role="status">
          Couldn&apos;t read it. <button onClick={() => void again()}>Try again</button>
        </p>
      )}
    </section>
  );
}

/** What people searched for today and didn't find. How often is there for everybody; the words are shown when somebody asks for them. */
function Nothing() {
  const recorded = useRecorded();
  const { cluster: c, can } = useSearch();
  const { go } = usePageAddress();
  const heard = useTyped(c.id, "24h");
  const one = theOne(useIndexes(c).value);
  const { shown, reading, wrong, show } = useWords("24h");
  const counts = heard.value;
  const open = shown?.no_results;
  const rows = (open ?? counts?.no_results ?? []).slice(0, 5);
  const most = rows[0]?.no_hits || 1;
  const kept = !!counts?.indices.length;
  return (
    <section className="ns-list se-nothing" aria-label="Searches that found nothing">
      <header>
        <h2>
          Found nothing {kept && counts.totals.no_hit_rate !== null && <span>{`${share(counts.totals.no_hit_rate)} of searches today`}</span>}
        </h2>
        {!!rows.length && !open && can.contents && (
          <button
            className="rp-place"
            disabled={reading}
            onClick={show}
          >
            <Eye />
            {reading ? "Reading" : wrong ? "Try again" : "Show the words"}
          </button>
        )}
      </header>
      {!counts ? (
        heard.error ? (
          <div className="ns-quiet" role="alert">
            <p>It couldn&apos;t be read. {why(heard.error)}</p>
            <button className="rp-button" onClick={() => void heard.again()}>
              Try again
            </button>
          </div>
        ) : (
          <div className="ns-rows" aria-busy="true" />
        )
      ) : !kept ? (
        <div className="ns-quiet">
          <p>What people look for and don&apos;t find shows here, once an index keeps what&apos;s searched for.</p>
          {can.change && c.status.state === "loaded" && (
            <button className="rp-button" onClick={() => go({ place: "indexes", index: one })}>
              {one ? `Open ${one}` : "Choose an index"}
            </button>
          )}
        </div>
      ) : !rows.length ? (
        <div className="ns-quiet">
          <p>Every search found something today.</p>
        </div>
      ) : (
        <>
          <div className="ns-rows se-missed">
            {rows.map((r, i) => (
              <div key={i}>
                <strong>{open ? r.query : <s aria-label="Hidden" style={{ "--w": `${[74, 58, 34, 52, 66][i]}px` } as CSSProperties} />}</strong>
                <em>{r.no_hits === 1 ? "once" : `${formatCount(r.no_hits)} times`}</em>
                <u style={{ "--part": r.no_hits / most } as CSSProperties} />
              </div>
            ))}
          </div>
          {wrong ? (
            <footer role="alert" data-bad="">
              {wrong}
            </footer>
          ) : (
            <footer>
              {can.contents ? (
                <span>{recorded}</span>
              ) : (
                <span>
                  You can&apos;t see what people type. <AskAdmins environment={markOf(c)} />
                </span>
              )}
              <button className="rp-place" onClick={() => go({ place: "searches", range: "24h" })}>
                All searches
                <ChevronRight />
              </button>
            </footer>
          )}
        </>
      )}
    </section>
  );
}

/** The largest indexes, a data stream as one. */
function Indexes() {
  const { cluster: c, can, wake, doing } = useSearch();
  const { go } = usePageAddress();
  const heard = useIndexes(c);
  const indexes = useMemo(() => heard.value && gathered(heard.value).filter((h) => !h.system), [heard.value]);
  const largest = useMemo(() => indexes && families(indexes, "size").slice(0, 5), [indexes]);
  const [, open] = useDraft<string[]>(`search:families:${c.id}`, () => []);
  const most = largest?.[0]?.bytes || 1;
  const now = doing[c.id];
  const on = c.status.state === "loaded";
  return (
    <section className="ns-list" aria-label="Indexes">
      <header>
        <h2>
          Indexes {indexes && <span>{formatCount(indexes.length)}</span>}
        </h2>
        {!!indexes?.length && (
          <button className="rp-place" onClick={() => go({ place: "indexes" })}>
            All indexes
            <ChevronRight />
          </button>
        )}
      </header>
      {!indexes ? (
        heard.error && on ? (
          <div className="ns-quiet" role="alert">
            <p>Its indexes couldn&apos;t be read. {why(heard.error)}</p>
            <button className="rp-button" onClick={() => void heard.again()}>
              Try again
            </button>
          </div>
        ) : on ? (
          <div className="ns-rows" aria-busy="true" />
        ) : (
          <div className="ns-quiet">
            {c.spend_capped_at ? (
              <p>Its indexes show once it runs again. Nothing in them is lost.</p>
            ) : (
              <>
                <p role={now?.failed ? "alert" : undefined} data-bad={now?.failed ? "" : undefined}>
                  {now?.failed ? `It couldn't be woken. ${now.failed}` : "It's asleep, and costs nothing but what's stored. Its indexes show once it's awake."}
                </p>
                <button className="rp-button" disabled={!!now?.says} onClick={() => void wake(c)}>
                  <Power />
                  {now?.says ? "Waking" : now?.failed ? "Try again" : "Wake it"}
                </button>
              </>
            )}
          </div>
        )
      ) : indexes.length ? (
        <div className="ns-rows se-indexes">
          {largest!.map((h) => (
            <button key={isFamily(h) ? "family " + h.beginning : h.name + h.stream} onClick={() => (isFamily(h) ? (open([h.beginning]), go({ place: "indexes" })) : go({ place: "indexes", index: h.name }))}>
              <span>
                <strong>{isFamily(h) ? h.beginning + "…" : h.name}</strong>
                <small>{isFamily(h) ? `${formatCount(h.of.length)} indexes` : documents(h.docs)}</small>
              </span>
              <b>{formatBytes(h.bytes)}</b>
              <u style={{ "--part": h.bytes / most } as CSSProperties} />
            </button>
          ))}
        </div>
      ) : (
        <div className="ns-quiet">
          <p>No indexes yet. The first document makes one.</p>
          {can.change && (
            <button className="rp-button" onClick={() => go({ place: "indexes", make: "index" })}>
              Make one now
            </button>
          )}
        </div>
      )}
    </section>
  );
}
