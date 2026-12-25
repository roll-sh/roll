import { useEffect, useMemo, useRef, useState } from "react";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import type { NumbersRange } from "@/lib/numbers-api";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { useWindow } from "../numbers";
import { usePaced, type Pace } from "../pace";
import { Spend } from "../spend";
import { Button } from "../states";
import { endingAt, useBill, useMinutes } from "../stream/data";
import { Came, Fact, Quiet, Title, To, useMay } from "../stream/parts";
import { UsedBy } from "../used-by";
import { Again } from "./again";
import { First } from "./connect";
import { Live } from "./lately";
import { at, billOf, daysOf, holdsFailed, ranges, room, useBindings, useLogins, useOpenHost, useUsed, type Range } from "./data";
import { allHeaded, cameAlong, failedFrom, listOf, ranked, rate, waitingIn, whyOf, type Stands } from "./words";

const stored: Reading & { aside?: (v: number) => string } = { key: "stored_bytes", name: "Stored", ...as.bytes };
// What still gets worked on by itself. Failed ones are counted beside the queues.
const waiting: Reading = { key: "waiting", name: "Waiting", ...as.count };
const rates: readonly Pace[] = [
  { key: "messages_in", name: "In", like: "messages_out" },
  { key: "messages_out", name: "Taken", like: "messages_in" },
];
const fails: readonly Pace[] = [{ key: "failed", name: "Failed" }];
// Where only days are known, a day's messages are counted.
const daily: readonly Reading[] = [
  { key: "messages_in", name: "In / day", ...as.count },
  { key: "messages_out", name: "Taken / day", ...as.count },
];
const parts = { messages: "Messages", connections: "Connections", stored: "Stored" };

export function Overview() {
  const { id, host, queues, awake } = useOpenHost();
  const { asked, go } = usePageAddress();
  const may = useMay();
  const window = useWindow(asked);
  const minutes = useMinutes(at(id), window);
  const used = useUsed(host);
  // A server without them still has every day it charged for.
  const range: Range = ranges.find((r) => r === asked.range) ?? "30d";
  const days = useMemo(() => used.value ? daysOf(used.value, range, Date.now() / 1000, host) : undefined, [used.value, range, host]);
  const off = minutes.value === null;
  // Nobody tells this person what went through it before: what happens now is all there is to draw.
  const untold = off && used.value === null;
  const live = asked.range === "live" || untold;
  const list = queues.value?.list;
  const now = useMemo(() => list && waitingIn(list), [list]);
  const series = useMemo(
    () => minutes.value && (window.to ? minutes.value : endingAt(minutes.value, { waiting: now?.waiting, connections: host.connections })),
    [minutes.value, window.to, now, host.connections],
  );
  const numbers = off ? { ...used, value: days } : { ...minutes, value: series ?? undefined };
  // The number says little; whether it grows is what somebody looks for.
  const way = useMemo(() => queues.value && allHeaded(queues.value), [queues.value]);
  const waits = useMemo(() => ({ ...waiting, aside: (v: number) => (v === 1 ? "message" : "messages") + (way && v === now?.waiting ? `, ${way}` : "") }), [way, now]);
  const marks = useDeployMarks();
  const spent: Follow = useRef(() => {});
  const billed = useBill(at(id), asked.month);
  const month = asked.month ?? new Date().toISOString().slice(0, 7);
  const own = useMemo(() => used.value ? billOf(used.value, month, Date.now() / 1000) : undefined, [used.value, month]);
  const bill = billed.value === null ? own : billed.value?.metered ? billed.value : undefined;
  const since = used.value?.daily[0]?.day;
  const limit = host.limits["max-connections"];
  const [through, failed] = [usePaced(series, rates), usePaced(series, fails)];
  const readings = useMemo<Reading[]>(
    () => [
      ...(off ? daily : through),
      { key: "connections", name: "Connections", ...as.count, read: (v) => [formatCount(Math.round(v)), limit > 0 ? ` of ${formatCount(limit)} at most` : ""], axis: formatCount },
      ...failed,
      ...(minutes.value?.series.waiting ? [stored] : []),
    ],
    [limit, off, minutes.value, through, failed],
  );

  if ((awake ? list && !list.length : !host.queues) && !host.rates.publish)
    return (
      <div className="fl">
        <First />
      </div>
    );
  return (
    <div className="fl" data-days={off || undefined}>
      <div className="fl-top">
        <p className="fl-quiet">
          <UsedBy />
        </p>
        {!untold && (
          <div className="rc-ranges" role="group" aria-label="As it happens">
            <button aria-pressed={live} onClick={() => go({ range: "live", to: null, at: null })}>
              Live
            </button>
          </div>
        )}
        {untold ? null : off ? (
          <div className="rc-ranges" role="group" aria-label="Range">
            {ranges.map((r) => (
              <button key={r} aria-pressed={!live && r === range} onClick={() => go({ range: r === "30d" ? null : r, at: null })}>
                {r}
              </button>
            ))}
          </div>
        ) : (
          <Ranges {...window} range={live ? ("" as NumbersRange) : window.range} pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === "24h" ? null : range }) })} />
        )}
      </div>
      {may.manage && <CameAlong />}
      {live ? <Live marks={marks} /> : <Chart of={numbers} readings={readings} below={minutes.value?.series.waiting ? waits : stored} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={off ? undefined : window.to} at={window.at} runs={off ? undefined : awake} marks={marks} follow={spent} />}
      <div className="fl-both">
        {awake ? <Fullest /> : <Asleep />}
        {(bill || billed.value === undefined || (billed.value === null && used.value !== null)) && <Spend bill={bill} month={asked.month} late={bill ? undefined : used.error ? used.again : billed.error ? billed.again : undefined} parts={parts} since={since} pick={(m) => go({ month: m }, true)} follow={spent} />}
      </div>
    </div>
  );
}

/** Logins from before the host was moved here, until each is renewed or deleted. */
function CameAlong() {
  const came = cameAlong(useLogins(useOpenHost().host).value?.list ?? []);
  return (
    came && (
      <Came>
        {came.says} <To change={{ place: "settings", item: "logins" }}>Look at {came.one ? "it" : "them"}</To>
      </Came>
    )
  );
}

/** Nothing here asks it anything that would wake it: what it held is from when it fell asleep. */
function Asleep() {
  const { host, wake } = useOpenHost();
  return (
    <section>
      <Title name="It sleeps" />
      <p className="fl-says">Nobody is connected, so it costs only what it stores. An app that connects wakes it.</p>
      <dl className="fl-figures">
        <Fact name="Queues">{formatCount(host.queues)}</Fact>
        <Fact name="Messages in them">{formatCount(host.messages_ready + host.messages_unacked)}</Fact>
        <Fact name="Stored">{formatBytes(host.stored_bytes)}</Fact>
      </dl>
      <div className="fl-decide">
        <Button onClick={wake}>Show its queues</Button>
        <Quiet>That wakes it.</Quiet>
      </div>
    </section>
  );
}

/** What needs somebody first, then where the most goes through. */
function Fullest() {
  const { id, queues, awake } = useOpenHost();
  const bindings = useBindings(id, awake && !!queues.value?.list.some((q) => holdsFailed(q)));
  const all = useMemo(() => (queues.value ? ranked(queues.value) : []), [queues.value]);
  const [said, say] = useState("");
  useEffect(() => {
    if (!said) return;
    const id = setTimeout(() => say(""), 6000);
    return () => clearTimeout(id);
  }, [said]);
  const sum = waitingIn(queues.value?.list ?? []);
  const rows = all.slice(0, room);
  // A few messages in a queue that's worked on are nothing: its bar is nearly empty.
  const top = Math.max(100, ...rows.map((r) => (r.q.type === "stream" ? 0 : r.q.messages_ready)));
  return (
    <section>
      <Title name="Queues" count={queues.value && formatCount(all.length)} all={{ place: "queues" }}>
        {queues.value && (
          <p className="fl-quiet fl-sum" role="status">
            {said || (sum.waiting ? `${formatCount(sum.waiting)} waiting` : "Nothing waits") + (sum.failed ? `, ${formatCount(sum.failed)} failed` : "")}
          </p>
        )}
      </Title>
      <ul className="fl-queues">
        {rows.map((r) => (
          <One key={r.q.name} {...r} say={say} part={r.q.messages_ready / top} from={holdsFailed(r.q) ? failedFrom(r.q.name, queues.value!.list, bindings.value) : []} />
        ))}
      </ul>
      {queues.error && <Quiet>Couldn&apos;t read its queues. {whyOf(queues.error)}</Quiet>}
    </section>
  );
}
function One({ q, how, part, from, say }: Stands & { say: (done: string) => void; part: number; from: readonly string[] }) {
  const failed = holdsFailed(q) && q.messages_ready > 0;
  const stream = q.type === "stream";
  return (
    <li>
      <To change={{ place: "queues", item: q.name }}>
        <span className="fl-name">
          <strong>{q.name}</strong>
          <small data-bad={how.bad ? "" : undefined}>{failed && from.length ? `From ${listOf(from)}` : how.says}</small>
        </span>
        <span className="fl-full" data-bad={how.bad ? "" : undefined}>
          {!stream && <i style={{ transform: `scaleX(${part})` }} />}
        </span>
        <span className="fl-end">
          <b>{formatCount(q.messages_ready)}</b> {stream ? "kept" : failed ? "failed" : "waiting"}
        </span>
        {!failed && <span className="fl-end">{rate(q.rates.publish)} / sec in</span>}
      </To>
      {failed && <Again q={q} say={say} />}
    </li>
  );
}
