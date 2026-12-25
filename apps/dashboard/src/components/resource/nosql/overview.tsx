import { useMemo, useRef, type CSSProperties } from "react";
import { ChevronRight, Power } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, sizeOf, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { Again } from "../doing";
import { useOpenCard } from "../open";
import { none, numbersAhead, useNumbers, useSpend, useUsual, useWindow, type OrNone, type Series } from "../numbers";
import { usePaced, type Pace } from "../pace";
import { money, Spend } from "../spend";
import { lasted } from "../trace";
import { BranchMenu } from "./branch-menu";
import { First } from "./connect";
import { theirs } from "./activity";
import { calledIn, pathOf, useActivity, useMonth, useNosql, useSchema, useWeek } from "./data";
import { largest, partitionOf, partitionsOf, tablesOf } from "./tables";
import { firstTable } from "./tables-place";

const failed = (n: number) => `${formatCount(n)} failed`;
const rates: readonly Pace[] = [
  { key: "reads", name: "Reads", wrong: { key: "read_errors", counted: true, say: failed } },
  { key: "writes", name: "Writes", wrong: { key: "write_errors", counted: true, say: failed } },
];
const others: readonly Reading[] = [
  {
    key: "latency_p95_ms",
    name: "Latency p95",
    ...as.ms,
    also: { key: "latency_p99_ms", name: "p99" },
  },
  { key: "connections_max", name: "Connections", ...as.count },
];
const stored: Reading = { key: "stored_bytes", name: "Stored", ...as.bytes };
/** What a server that keeps no numbers still has: what each day was charged by. */
const daily = { steps: true, read: (v: number): [string, string] => [formatCount(Math.round(v)), " a day"], axis: (v: number) => formatCount(Math.round(v)) };
const days: readonly Reading[] = [
  { key: "reads_day", name: "Reads", ...daily },
  { key: "writes_day", name: "Writes", ...daily },
  { key: "awake_s", name: "Awake", steps: true, top: 86_400, read: (v) => [`${+(v / 3600).toFixed(1)}`, " h a day"], axis: (v) => `${Math.round(v / 3600)} h` },
];
const parts = { reads: "Reads", writes: "Writes", compute: "Awake", stored: "Stored", out: "Sent" };

/** It was made today, and in all that time nobody has connected. */
function untouched(created: number, connections: number, numbers: OrNone<Series> | undefined) {
  if (!numbers || numbers === none || connections || created < Date.now() / 1000 - 86_400) return false;
  const { connections_max: open, reads, writes } = numbers.totals;
  return numbers.from <= created && !open && !reads && !writes;
}

export function Overview() {
  const { db, all } = useNosql();
  const { asked, go } = usePageAddress();
  const at = pathOf(db.id);
  const usual = useUsual(at, db.created_at);
  const window = useWindow(asked, usual);
  const numbers = useNumbers(at, window);
  const paced = usePaced(numbers.value === none ? null : numbers.value, rates);
  const readings = useMemo(() => [...paced, ...others], [paced]);
  const bill = useSpend(at, asked.month);
  const marks = useDeployMarks();
  const spent: Follow = useRef(() => {});
  const size = useMemo(() => ({ ...stored, now: db.storage_bytes ?? undefined }), [db.storage_bytes]);
  const counted = numbers.value !== none;
  const week = useWeek(db, !counted);
  const costs = bill.value !== none && (!bill.value || bill.value.metered);

  if (all.length === 1 && (untouched(db.created_at, db.connections, numbers.value) || (!counted && !db.status.metrics.requests && db.created_at > Date.now() / 1000 - 86_400)))
    return (
      <div className="ns-overview">
        <First />
      </div>
    );
  return (
    <div className="ns-overview">
      <div className="ns-controls">
        <BranchMenu />
        <Says failed={numbers.value && numbers.value !== none && !numbers.value.series.read_errors ? numbers.value.totals.errors : 0} />
        {counted && (
          <Ranges
            {...window}
            since={db.created_at}
            ahead={(range) => numbersAhead(at, { range })}
            pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === usual ? null : range }) })}
          />
        )}
      </div>
      {counted ? (
        <Chart key={db.id} of={numbers} readings={readings} below={size} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} at={window.at} since={db.created_at} runs={db.state === "running"} marks={marks} follow={spent} />
      ) : (
        <>
          <Chart of={week} readings={days} metric={asked.metric} pick={(metric) => go({ metric }, true)} since={db.created_at} />
          <Figures />
        </>
      )}
      <div className="ns-bottom">
        <Tables />
        {!costs ? (
          <Month />
        ) : (
          <Spend
            bill={bill.value && bill.value !== none && bill.value.metered ? bill.value : undefined}
            month={asked.month}
            late={bill.error ? bill.again : undefined}
            of={all.length > 1 ? `Only ${calledIn(all, db)}` : ""}
            parts={parts}
            since={db.created_at}
            pick={(month) => go({ month }, true)}
            follow={spent}
          />
        )}
      </div>
    </div>
  );
}

/** What isn't as usual about this one, in a few words. */
function Says({ failed }: { /** Reads and writes together, for a server that doesn't tell them apart. */ failed?: number | null }) {
  const { db, doing } = useNosql();
  const now = doing[db.id];
  const left = db.expires_at && db.expires_at - Date.now() / 1000;
  const words = [db.read_only && "Read only", db.schema_only && "Tables without their rows", left && (left > 0 ? `Deleted in ${lasted(left)}` : "About to be deleted")].filter(Boolean).join(" · ");
  if (now?.failed)
    return (
      <p className="ns-says" role="alert" data-bad="">
        {now.failed} <Again of={now} />
      </p>
    );
  return (
    <>
      {words && <p className="ns-says">{words}</p>}
      {/* Whether that's bad is said at the top of the page: a few of millions aren't. */}
      {!!failed && <p className="ns-says">{`${formatCount(failed)} ${failed === 1 ? "read or write" : "reads and writes"} failed`}</p>}
    </>
  );
}

/** What it holds and does now, under days that only say what it did. */
function Figures() {
  const { db } = useNosql();
  const facts = [
    ["Stored", db.storage_bytes === null ? "–" : sizeOf(db.storage_bytes).join(" ")],
    ["Connections", formatCount(db.connections)],
    ["Sleeps after", db.idle_timeout ? lasted(db.idle_timeout) : "Never"],
    ["Goes back", db.history_retention ? lasted(db.history_retention) : "Off"],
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
  const { db } = useNosql();
  const { value, error, again } = useMonth(db.id, true);
  const c = value?.cost;
  return (
    <section className="ns-month" aria-label="What it costs">
      <h2>This month so far</h2>
      {c && (
        <>
          <strong>{money(c.total_usd).replace(/^l/, "L")}</strong>
          <dl>
            {Object.entries({ Reads: c.read_usd, Writes: c.write_usd, Awake: c.compute_usd, Stored: c.storage_usd, Sent: c.egress_usd }).map(([name, usd]) => (
              <div key={name}>
                <dt>{name}</dt>
                <dd>{money(usd)}</dd>
              </div>
            ))}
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

/** The largest tables, what each is looked up by, and how much of it all they are. */
function Tables() {
  const { db, wake, doing, write } = useNosql();
  const { can } = useOpenCard();
  const { go } = usePageAddress();
  const schema = useSchema(db);
  const activity = useActivity(db.id);
  const tables = useMemo(() => schema.value && largest(tablesOf(schema.value)), [schema.value]);
  const all = tables?.reduce((n, t) => n + t.bytes, 0) || 1;
  const slow = db.state === "running" ? theirs(activity.value?.slow_queries ?? []).length : 0;
  const waking = !!doing[db.id]?.says;
  return (
    <section className="ns-list" aria-label="Tables">
      <header>
        <h2>
          Tables {tables && <span>{formatCount(tables.length)}</span>}
        </h2>
        {!!tables?.length && (
          <button className="rp-place" onClick={() => go({ place: "tables" })}>
            All tables
            <ChevronRight />
          </button>
        )}
      </header>
      {!tables ? (
        schema.error && db.state === "running" ? (
          <div className="ns-quiet" role="alert">
            <p>Its tables couldn't be read. {schema.error.message}</p>
            <button className="rp-button" onClick={() => void schema.again()}>
              Try again
            </button>
          </div>
        ) : db.state === "running" ? (
          <div className="ns-rows" aria-busy="true" />
        ) : (
          <div className="ns-quiet">
            <p>It's asleep, and costs nothing but what's stored. Its tables show once it's awake.</p>
            <button className="rp-button" disabled={waking} onClick={() => void wake(db)}>
              <Power />
              {waking ? "Waking" : "Wake it"}
            </button>
          </div>
        )
      ) : tables.length ? (
        <>
          <div className="ns-rows">
            {tables.slice(0, 5).map((t) => (
              <button key={t.full} onClick={() => go({ place: "tables", table: t.full })}>
                <span>
                  <strong>
                    <i>{t.keyspace.name}.</i>
                    {t.name}
                  </strong>
                  <small>by {t.partition_key.join(", ")}</small>
                </span>
                <em title={`One partition is one ${partitionOf(t)}: everything stored under it`}>{partitionsOf(t)}</em>
                <b>{formatBytes(t.bytes)}</b>
                <u style={{ "--part": t.bytes / all } as CSSProperties} />
              </button>
            ))}
          </div>
          <footer>
            <span>
              Partitions <b>about {formatCount(tables.reduce((n, t) => n + (t.stats?.partitions ?? 0), 0))}</b>
            </span>
            {!!slow && (
              <button className="rp-place" onClick={() => go({ place: "activity" })}>
                Slow queries <b>{formatCount(slow)}</b>
                <ChevronRight />
              </button>
            )}
          </footer>
        </>
      ) : (
        <div className="ns-quiet">
          <p>No tables yet.</p>
          {can.contents && can.change && (
            <button className="rp-button" onClick={() => write(firstTable(db.datacenter))}>
              Make one in CQL
            </button>
          )}
        </div>
      )}
    </section>
  );
}
