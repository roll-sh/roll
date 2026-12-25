import { useMemo, useRef, useState } from "react";
import { formatCount } from "@/lib/format-count";
import { NoAnswer } from "@/lib/in-time";
import { useKnown } from "@/lib/known";
import { MEMORY_STEPS, redisApi, type RedisUsage } from "@/lib/redis-api";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, sizeOf, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { none, numbersAhead, useUsual, useWindow } from "../numbers";
import { usePaced, type Pace } from "../pace";
import { refusal, type Refusal } from "../doing";
import { Refused } from "../settings";
import { Spend } from "../spend";
import { lasted } from "../trace";
import { Awake, useAwake } from "./awake";
import { BranchMenu } from "./branch-menu";
import { First } from "./connect";
import { awake, isFull, partOf, pathOf, useBill, useRedis, useRedisNumbers, why, type Db } from "./data";
import { useFill, WhatFills } from "./fill";
import { limitOf } from "./words";

const rates: readonly Pace[] = [
  { key: "commands", name: "Commands" },
  { key: "net_bytes", name: "Traffic", bytes: true },
];
const others: readonly Reading[] = [
  {
    key: "hits",
    name: "Hit rate",
    top: 100,
    read: (v) => [v >= 99.95 ? "100" : v.toFixed(1), "%"],
    axis: (v) => v + "%",
    // Of the reads that asked for a key, how many found it. Nothing where none was asked for.
    from: (at) => {
      const [found, missed] = [at("hits") ?? 0, at("misses") ?? 0];
      return found + missed ? (found / (found + missed)) * 100 : null;
    },
  },
  { key: "latency_p95_ms", name: "Latency p95", read: (v) => [v < 10 ? v.toFixed(2) : v.toFixed(0), " ms"] },
  { key: "connections_max", name: "Connections", ...as.count },
];
const memory: Reading = {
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
};

const MB = 1024 ** 2;
const DAY = 86_400;

/** It was made today and holds nothing, and nobody has sent it a command. */
function useUntouched(d: Db) {
  const young = d.created_at > Date.now() / 1000 - DAY && !d.parent_id;
  const { value } = useKnown<RedisUsage>(young && !awake(d) ? `${pathOf(d.id)}/usage?days=1` : null, { read: () => redisApi.usage(d.id, 1) });
  if (!young) return false;
  return awake(d) ? !d.status.keys && !d.status.commands : value?.commands === 0;
}

export function Overview() {
  const { db, all } = useRedis();
  const { asked, go } = usePageAddress();
  const at = pathOf(db.id);
  const usual = useUsual(at, db.created_at);
  const window = useWindow(asked, usual);
  const numbers = useRedisNumbers(db.id, window);
  const [commands, traffic] = usePaced(numbers.value === none ? null : numbers.value, rates);
  const readings = useMemo(() => [commands, ...others, traffic], [commands, traffic]);
  const bill = useBill(db.id, asked.month);
  const marks = useDeployMarks();
  const untouched = useUntouched(db) && all.length === 1;
  const fill = useFill(!untouched);
  const awakeFor = useAwake(db);
  const spent: Follow = useRef(() => {});
  const used = awake(db) ? db.status.used_memory : ("asleep" as const);
  const limit = db.max_memory_mb * MB;
  const below = useMemo(() => {
    const line = numbers.value && numbers.value !== none ? numbers.value.series.memory_bytes : undefined;
    // A full one goes a little over and back. The chart ends at the limit all the same.
    const within = !!line && line.every((v) => v === null || v <= limit * 1.05);
    return { ...memory, now: used, ...(within && { top: limit }) };
  }, [numbers.value, used, limit]);
  const charted = numbers.value !== none;
  const month = bill.value && bill.value !== none && bill.value.metered ? bill.value : null;
  /** What it cost, or its place while that's on its way. */
  const spends = month || (!bill.value && charted);

  if (untouched)
    return (
      <div className="rd-overview">
        <First />
      </div>
    );
  return (
    <div className="rd-overview">
      <div className="rd-controls">
        <BranchMenu />
        {charted && (
          <Ranges
            {...window}
            since={db.created_at}
            ahead={(range) => numbersAhead(at, { range })}
            pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === usual ? null : range }) })}
          />
        )}
      </div>
      {isFull(db) && <Full />}
      {charted ? (
        <Chart key={db.id} of={numbers} readings={readings} below={below} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} at={window.at} since={db.created_at} marks={marks} follow={spent} />
      ) : (
        <Now />
      )}
      <div className="rd-bottom" data-alone={spends || awakeFor ? undefined : ""}>
        {fill.value !== null && <WhatFills fill={fill} />}
        {(spends || awakeFor) && (
          <div className="rd-cost">
            {spends && (
              <Spend bill={month ?? undefined} month={asked.month} late={bill.error ? bill.again : undefined} parts={{ memory: "Memory", commands: "Commands", stored: "Stored", out: "Traffic out" }} since={db.created_at} pick={(month) => go({ month }, true)} follow={spent} />
            )}
            {awakeFor && <Awake of={awakeFor} used={!spends} />}
          </div>
        )}
      </div>
    </div>
  );
}

/** Memory is full and it's set to refuse writes: the one thing here that needs somebody now. */
function Full() {
  const { db, can, change } = useRedis();
  const [refused, refuse] = useState<Refusal>();
  const more = MEMORY_STEPS.find((mb) => mb > db.max_memory_mb);
  const raise = () => {
    refuse(undefined);
    change({ max_memory_mb: more }).catch((e) => {
      if (!(e instanceof NoAnswer)) void change({ max_memory_mb: db.max_memory_mb }).catch(() => {});
      refuse(refusal(e, "Not saved. " + why(e), raise));
    });
  };
  return (
    <div className="rd-full" role="alert">
      <p>
        {partOf(db) >= 1 ? (
          <>
            <strong>Memory is full.</strong> Writes are refused until keys are deleted or expire.
          </>
        ) : (
          <>
            <strong>Memory is almost full.</strong> Once it is, writes are refused.
          </>
        )}
      </p>
      {can.change && more && (
        <button className="rp-button" onClick={raise}>
          Raise to {limitOf(more)}
        </button>
      )}
      {refused && <Refused {...refused} />}
    </div>
  );
}

/** How it stands now, where the server keeps no numbers of before. */
function Now() {
  const { db } = useRedis();
  const s = db.status;
  const up = awake(db);
  const limit = db.max_memory_mb * MB;
  const [most, unit] = sizeOf(limit);
  return (
    <dl className="rd-now" data-asleep={up ? undefined : ""}>
      <div data-wide data-bad={isFull(db) || undefined}>
        <dt>Memory</dt>
        <dd>
          {up ? sizeOf(s.used_memory ?? 0, limit)[0] : "0"}
          <small>
            {" "}
            / {most} {unit}
          </small>
        </dd>
        <i>
          <i style={{ transform: `scaleX(${Math.min(1, partOf(db))})` }} />
        </i>
      </div>
      {[
        ["Keys", up && formatCount(s.keys ?? 0)],
        ["Connections", up && formatCount(s.connections ?? 0)],
        ["Commands since it woke", up && formatCount(s.commands ?? 0)],
      ].map(([name, value]) => (
        <div key={name as string}>
          <dt>{name}</dt>
          <dd>{value === false ? "–" : value}</dd>
        </div>
      ))}
      <div>
        <dt>Falls asleep</dt>
        <dd>{db.idle_timeout_s ? <>{lasted(db.idle_timeout_s)}</> : "Never"}</dd>
      </div>
    </dl>
  );
}
