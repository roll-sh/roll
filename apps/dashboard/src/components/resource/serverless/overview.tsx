import { useMemo } from "react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import type { ServerlessUsage } from "@/lib/serverless-api";
import { usePageAddress } from "../address";
import { as, Chart, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import type { Heard } from "@/lib/known";
import { money } from "../spend";
import { lasted } from "../trace";
import { BranchMenu } from "./branch-menu";
import { Connecting, First } from "./connect";
import { daysAhead, spans, useDays, useInfo, usePage, type Days, type Span } from "./data";

const count = { ...as.count, read: (v: number) => [formatCount(v)] as const };
const readings: readonly Reading[] = [
  { key: "queries", name: "Queries", ...count },
  { key: "rows_read", name: "Rows read", ...count },
  { key: "rows_written", name: "Rows written", ...count },
];

export function Overview() {
  const { product, db } = usePage();
  const { asked, go } = usePageAddress();
  // Only ranges that show more than the one before: nothing is older than the database.
  const all = Object.keys(spans) as Span[];
  const ranges = all.filter((_, i) => !i || Date.now() - db.created_ms > spans[all[i - 1]] * 86_400_000);
  const span = ranges.find((s) => s === asked.range) ?? ranges.find((s) => s === "30d") ?? ranges[0];
  const days = useDays(product, db.id, span);
  const marks = useDeployMarks();
  const series = useMemo((): Heard<Days["series"]> => ({ ...days, value: days.value?.series }), [days]);

  if (db.last_used_ms === null && !db.parent_id && !days.value?.usage.queries)
    return (
      <div className="rd-overview">
        <First />
      </div>
    );
  return (
    <div className="rd-overview">
      <div className="rd-controls">
        <BranchMenu />
        {ranges.length > 1 && (
          <div className="rc-ranges" role="group" aria-label="Range">
            {ranges.map((s) => (
              <button key={s} aria-pressed={s === span} onPointerEnter={() => daysAhead(product, db.id, s)} onClick={() => go({ range: s === "30d" ? null : s, at: null })}>
                {s}
              </button>
            ))}
          </div>
        )}
      </div>
      <Chart key={db.id} of={series} readings={readings} metric={asked.metric} pick={(metric) => go({ metric }, true)} since={Math.floor(db.created_ms / 1000)} marks={marks} />
      <div className="sv-both">
        <Connecting />
        <Cost usage={days.value?.usage} since={db.created_ms} />
      </div>
    </div>
  );
}

/** What it did in the days that are shown, and what that cost once there are prices. Its place is there before the answer is. */
function Cost({ usage, since }: { usage?: ServerlessUsage; since: number }) {
  const { product } = usePage();
  const { value: info } = useInfo(product);
  const p = info?.pricing;
  const what = p ? "Cost" : "Use";
  const has = usage?.account;
  const rows = [
    ["Stored", usage && formatBytes(usage.storage_bytes), usage?.cost?.storage_usd, p && `${money(p.usd_per_gb_month)} for a GB a month, its history too`],
    ["Rows read", usage && formatCount(usage.rows_read), usage?.cost?.rows_read_usd, p && `${rate(p.usd_per_million_rows_read)} a million`],
    ["Rows written", usage && formatCount(usage.rows_written), usage?.cost?.rows_written_usd, p && `${rate(p.usd_per_million_rows_written)} a million`],
    ["Working time", usage && worked(usage.work_ms), undefined, p && "Counted, not charged for"],
  ] as const;
  const lived = Math.max(1, Math.ceil((Date.now() - since) / 86_400_000));
  const shown = usage && Math.min(usage.days, lived);
  return (
    <section className="sv-cost" aria-label={what} aria-busy={!usage}>
      <h2>{shown ? (shown === 1 ? `${what} today` : `${what} of the last ${shown} days`) : what}</h2>
      {p && <strong>{usage?.cost ? money(usage.cost.total_usd) : "\u00a0"}</strong>}
      <dl>
        {rows.map(([name, much, usd, how]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>{much}</dd>
            {p && <dd>{usd !== undefined && money(usd)}</dd>}
            {p && <small>{how}</small>}
          </div>
        ))}
      </dl>
      <p>{p ? "While nobody uses it, only what's stored costs anything." : info && "Nothing is charged for it yet."}</p>
      {has && <p>{`This account has ${formatCount(has.databases)} of ${has.plan ? `the ${has.plan} plan's` : "at most"} ${formatCount(has.max_databases)} ${product.name} databases, and stores ${formatBytes(has.stored_bytes)} of its ${formatBytes(has.max_stored_bytes)}.`}</p>}
      {has && has.all_bytes >= has.max_all_bytes && (
        <p data-full={has.all_bytes >= has.stops_at_bytes ? (has.stops_from_ms ? "soon" : "now") : undefined}>
          {`With their history and the deleted ones they store ${formatBytes(has.all_bytes)}. ${stops(has)}. What helps: keep a shorter history${has.plan ? ", delete a database for good, or change the plan" : ", or delete a database for good"}.`}
        </p>
      )}
    </section>
  );
}

/** What an account that stores too much with its history can't do, now or from when on. */
function stops(has: NonNullable<ServerlessUsage["account"]>) {
  if (has.all_bytes < has.stops_at_bytes) return `No new database is made now, and at ${formatBytes(has.stops_at_bytes)} nothing can be written any more`;
  if (!has.stops_from_ms) return "Nothing can be written until there is room again";
  const from = new Date(has.stops_from_ms).toLocaleDateString(undefined, { month: "long", day: "numeric" });
  return `${has.plan ? "The plan was a larger one before" : "It could store more before"}. From ${from} on nothing can be written any more, unless they store less than ${formatBytes(has.stops_at_bytes)} by then`;
}

/** "840 ms", "12.3 s", "3h 15m". */
const worked = (ms: number) => (ms < 1000 ? `${ms} ms` : ms < 120_000 ? `${(ms / 1000).toFixed(1)} s` : lasted(ms / 1000));

/** A price for a million of something can be far less than a cent. */
const rate = (usd: number) => (usd > 0 && usd < 0.1 ? `$${Number(usd.toPrecision(2))}` : money(usd));
