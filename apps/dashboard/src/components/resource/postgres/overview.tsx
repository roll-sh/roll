import { useMemo, useRef } from "react";
import { formatCount } from "@/lib/format-count";
import { formatBytes, type Branch } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, sizeOf, type Follow, type Below, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { useOpenCard } from "../open";
import { usePaced, type Pace } from "../pace";
import { none, numbersAhead, useNumbers, useUsual, useWindow, type OrNone, type Series } from "../numbers";
import { Spend } from "../spend";
import { BranchMenu } from "./branch-menu";
import { branchPath, useBill, useDb } from "./data";
import { First } from "./connect";
import { Lanes } from "./lanes";

/** Queries and their time are first where the server counts them. */
const rates: readonly Pace[] = [{ key: "queries", name: "Queries", wrong: { key: "errors", counted: true, say: (n) => `${formatCount(n)} failed` } }];
const others: readonly Reading[] = [
  // Waiting for a connection of the pooled URL is part of how long it takes.
  { key: "latency_p95_ms", name: "Latency p95", ...as.ms, also: { key: "latency_p50_ms", name: "p50" }, wrong: { key: "pooled_waiting_max", say: (n) => `${formatCount(n)} waiting` } },
  { key: "connections_max", name: "Direct connections", ...as.count },
  {
    key: "cpu_cores",
    name: "CPU",
    ...as.percent,
    // 1 CU is one core.
    from: (at) => {
      const [used, size] = [at("cpu_cores"), at("cu")];
      return used === null || !size ? null : Math.min(100, (used / size) * 100);
    },
  },
  {
    key: "memory_bytes",
    name: "Memory",
    ...as.bytes,
    read: (v, at) => {
      const limit = at("memory_limit_bytes");
      if (!limit) return as.bytes.read(v);
      const [most, unit] = sizeOf(limit);
      return [sizeOf(v, limit)[0], ` / ${most} ${unit}`];
    },
    axis: (v) => sizeOf(v).join(" "),
  },
];
const compute: Reading = { key: "cu", name: "Compute", steps: true, scale: "doubles", read: (v) => [`${+v.toFixed(2)} CU`] };

/** It was made today, and in all that time nobody has connected. */
function untouched({ created_at, endpoint }: Branch, numbers: OrNone<Series> | undefined) {
  if (!numbers || numbers === none || numbers.from > created_at || created_at < Date.now() / 1000 - 86_400) return false;
  const { connections_max: direct, pooled_clients_max: pooled, queries } = numbers.totals;
  return !!numbers.series.connections_max && !direct && !pooled && !queries && !endpoint?.connections;
}

export function Overview() {
  const { card } = useOpenCard();
  const { db, branch, draft } = useDb();
  const { asked, go } = usePageAddress();
  const at = branchPath(card.ref, branch.id);
  const usual = useUsual(at, branch.created_at);
  const window = useWindow(asked, usual);
  const numbers = useNumbers(at, window);
  const queries = usePaced(numbers.value === none ? null : numbers.value, rates);
  const readings = useMemo(() => [...queries, ...others], [queries]);
  const bill = useBill(card.ref, asked.month);
  const marks = useDeployMarks();
  const [lanes, spent, sync]: Follow[] = [useRef(() => {}), useRef(() => {}), useRef(() => {})];
  // What's pointed at in one is pointed at in all of them.
  const follow: Follow = useMemo(() => ({ current: (at) => (lanes.current(at), spent.current(at)) }), [lanes, spent]);

  const e = branch.endpoint;
  const cu = e?.state === "running" ? e.cu : e?.state === "suspended" ? "asleep" : undefined;
  const size = useMemo<Below>(() => ({ ...compute, now: cu }), [cu]);

  const known = bill.value && bill.value !== none && bill.value.metered ? bill.value : null;
  // What somebody pays is the whole database; a branch's part is one click away.
  const own = asked.spend === "branch" && db.branches.length > 1;
  const spend = useMemo(() => {
    if (!known || !own) return known;
    const part = known.branches.find((b) => b.branch_id === branch.id);
    // One that has used nothing yet isn't in the answer.
    return part ?? { ...known, total_usd: 0, projected_usd: 0, days: known.days.map((d) => ({ ...d, usd: 0 })), parts: known.parts.map((p) => ({ ...p, usd: 0 })) };
  }, [known, branch.id, own]);
  const each = useMemo(() => known && new Map(known.branches.map((b) => [b.branch_id ?? "", b.total_usd])), [known]);
  const gone = useMemo(() => known?.branches.reduce((n, b) => n + (b.name === null ? b.total_usd : 0), 0) ?? 0, [known]);
  const sizes = (own ? [branch] : db.branches).map((b) => b.storage_bytes);
  const stored = sizes.includes(null) ? "Stored" : `${formatBytes(sizes.reduce<number>((n, b) => n + b!, 0))} stored`;

  if (db.branches.length === 1 && !draft && untouched(branch, numbers.value))
    return (
      <div className="pg-overview">
        <First />
      </div>
    );
  return (
    <div className="pg-overview">
      <div className="pg-controls">
        <BranchMenu />
        {numbers.value !== none && (
          <Ranges
            {...window}
            since={branch.created_at}
            ahead={(range) => db.branches.slice(0, 7).forEach((b) => numbersAhead(branchPath(card.ref, b.id), { range }))}
            pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === usual ? null : range }) })}
          />
        )}
      </div>
      <Chart key={branch.id} of={numbers} readings={readings} below={size} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} at={window.at} since={branch.created_at} marks={marks} follow={follow} sync={sync} />
      <div className="pg-bottom" data-alone={numbers.value === none || undefined}>
        <Lanes window={window} spent={each ?? undefined} gone={gone} follow={lanes} sync={sync} />
        {(spend || !bill.value) && (
          <Spend
            bill={spend ?? undefined}
            month={asked.month}
            late={bill.error ? bill.again : undefined}
            of={own ? `Only ${branch.name}` : db.branches.length > 1 ? "All branches" : ""}
            other={db.branches.length > 1 ? () => go({ spend: own ? null : "branch" }, true) : undefined}
            parts={{ compute: "Compute", stored }}
            since={db.created_at}
            pick={(month) => go({ month }, true)}
            follow={spent}
          />
        )}
      </div>
    </div>
  );
}
