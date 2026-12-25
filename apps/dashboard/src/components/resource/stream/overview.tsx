import { useMemo, useRef } from "react";
import { formatCount } from "@/lib/format-count";
import { usePageAddress } from "../address";
import { as, Chart, Ranges, type Follow, type Reading } from "../chart";
import { useDeployMarks } from "../deploys";
import { useWindow } from "../numbers";
import { usePaced, type Pace } from "../pace";
import { money, Spend } from "../spend";
import { UsedBy } from "../used-by";
import { First } from "./connect";
import { at, endingAt, furthest, inTrouble, ranges, room, sinceMade, storesNone, useBill, useHours, useMinutes, useOpenStream, useTopic, type Group, type Range } from "./data";
import { Came, Fact, Quiet, Title, To, useMay } from "./parts";
import { cameAlong, dated, keptFor, since, standing, whyOf } from "./words";

const rates: readonly Pace[] = [
  { key: "messages_in", name: "Messages" },
  { key: "bytes_in", name: "Data in", bytes: true, like: "bytes_out" },
  { key: "bytes_out", name: "Data out", bytes: true, like: "bytes_in" },
];
const held: Reading = { key: "stored_bytes", name: "Stored", ...as.bytes };
const none: Reading = { ...held, read: (v) => (v ? as.bytes.read(v) : ["Nothing yet"]) };
const behind: Reading = { key: "lag", name: "Furthest behind", ...as.count };

export function Overview() {
  const { id, stream, groups } = useOpenStream();
  const may = useMay();
  const { asked, go } = usePageAddress();
  const window = useWindow(asked);
  const minutes = useMinutes(at(id), window);
  // A server without them still has every hour it charged for.
  const range: Range = ranges.find((r) => r === asked.range) ?? "24h";
  const hours = useHours(id, minutes.value === null ? range : null);
  const series = useMemo(() => minutes.value && (window.to ? minutes.value : endingAt(minutes.value, { lag: furthest(groups.value) })), [minutes.value, window.to, groups.value]);
  const byHour = useMemo(() => hours.value && sinceMade(hours.value.series, stream.created_at), [hours.value, stream.created_at]);
  const was = minutes.value === null ? byHour : (series ?? undefined);
  // Nobody ever wrote to it, so what it stores isn't something that couldn't be read.
  const empty = !stream.throughput.total_in_bytes && !stream.branch_of && !was?.series.stored_bytes?.some(Boolean);
  const value = useMemo(() => (was && empty ? storesNone(was) : was), [was, empty]);
  const numbers = minutes.value === null ? { ...hours, value } : { ...minutes, value };
  const readings = usePaced(value, rates);
  const stored = empty ? none : held;
  const marks = useDeployMarks();
  const spent: Follow = useRef(() => {});
  const bill = useBill(at(id), asked.month);
  // Each topic has its own from when it was made: said only where they all have the same.
  const keeps = new Set(stream.topic_list.map((t) => Number(t.configs["retention.ms"] ?? 604_800_000)));
  const kept = keeps.size === 1 && !stream.topic_list.some((t) => t.configs["cleanup.policy"]) ? [...keeps][0] : undefined;
  const lag = !!numbers.value?.series.lag;
  const size = useMemo<Reading & { aside?: (v: number) => string }>(
    () => (lag ? { ...behind, aside: (v: number) => (v === 1 ? "message" : "messages") } : { ...stored, aside: () => (empty || kept === undefined ? "" : kept < 0 ? "kept forever" : `kept ${keptFor(kept)}`) }),
    [lag, kept, stored, empty],
  );
  const tiles = useMemo(() => (lag ? [...readings, stored] : readings), [lag, readings, stored]);
  const month = bill.value && bill.value.metered ? bill.value : null;

  if (!stream.topic_list.length)
    return (
      <div className="fl">
        <First />
      </div>
    );
  return (
    <div className="fl">
      <div className="fl-top">
        <p className="fl-quiet">
          <UsedBy />
          {stream.branch_of && ` A copy, made ${dated(stream.branch_of.created_at * 1000)}`}
        </p>
        {minutes.value === null ? (
          <div className="rc-ranges" role="group" aria-label="Range">
            {ranges.map((r) => (
              <button key={r} aria-pressed={r === range} onClick={() => go({ range: r === "24h" ? null : r, at: null })}>
                {r}
              </button>
            ))}
          </div>
        ) : (
          <Ranges {...window} since={stream.created_at} pick={({ range, to }) => go({ to: null, at: null, ...(to === undefined && { range: range === "24h" ? null : range }) })} />
        )}
      </div>
      {may.manage && <CameAlong />}
      <Chart of={numbers} readings={tiles} below={size} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={minutes.value ? window.to : undefined} at={window.at} since={stream.created_at} runs={minutes.value ? true : undefined} marks={marks} follow={spent} />
      <div className="fl-both">
        <Topics groups={groups.value ? inTrouble(groups.value) : []} />
        {bill.value === null ? (
          <Month />
        ) : (
          (month || !bill.value) && <Spend bill={month ?? undefined} month={asked.month} late={bill.error ? bill.again : undefined} parts={{ stored: "Stored", requests: "Requests", traffic: "Traffic" }} since={stream.created_at} pick={(m) => go({ month: m }, true)} follow={spent} />
        )}
      </div>
    </div>
  );
}

/** Keys from before the stream was moved here, until each is revoked. */
function CameAlong() {
  const came = cameAlong(useOpenStream().stream.keys);
  return (
    came && (
      <Came>
        {came.says} <To change={{ place: "settings", item: "keys" }}>Look at {came.one ? "it" : "them"}</To>
      </Came>
    )
  );
}

/** What a month comes to if it goes on as in the last week: all a server without a bill by the day can say. */
function Month() {
  const { id } = useOpenStream();
  const { value, error, again } = useHours(id, "7d");
  const m = value?.month;
  return (
    <section className="fl-month" aria-label="What it costs">
      <Title name="A month at this rate" />
      {m && (
        <>
          <strong>{money(m.total).replace(/^l/, "L")}</strong>
          <dl className="fl-facts">
            <Fact name="Stored">{money(m.s3_storage + m.local_storage)}</Fact>
            <Fact name="Requests">{money(m.requests)}</Fact>
            <Fact name="Traffic">{money(m.transfer)}</Fact>
          </dl>
          <Quiet>From the last 7 days</Quiet>
        </>
      )}
      {!m && error && (
        <p className="fl-quiet" role="status">
          Couldn&apos;t read it.{" "}
          <button className="fl-again" onClick={() => void again()}>
            Try again
          </button>
        </p>
      )}
    </section>
  );
}

/** The topics somebody has to look at, then those that are read by the most. Each is a line that ends now: a group stands at its end, or before what nobody reads for it. */
function Topics({ groups: bad }: { groups: readonly Group[] }) {
  const { stream, groups } = useOpenStream();
  const readers = useMemo(() => {
    const of = new Map<string, Group[]>();
    for (const g of Object.values(groups.value?.whole ?? {})) for (const t of g.on) of.set(t.topic, [...(of.get(t.topic) ?? []), g]);
    return of;
  }, [groups.value]);
  const wrong = new Set(bad.flatMap((g) => g.on.filter((t) => t.lag).map((t) => t.topic)));
  const rows = stream.topic_list
    .map((t, i) => ({ t, i, on: readers.get(t.name) ?? [] }))
    .sort((a, b) => Number(wrong.has(b.t.name)) - Number(wrong.has(a.t.name)) || Number(b.on.length > 0) - Number(a.on.length > 0) || a.i - b.i)
    .slice(0, room);
  return (
    <section>
      <Title name="Topics" count={formatCount(stream.topic_list.length)} all={{ place: "topics" }} />
      <ul className="fl-lanes">
        {rows.map(({ t, on }) => (
          <Lane key={t.id} topic={t.name} on={on} heard={!!groups.value} />
        ))}
      </ul>
      {groups.error && <Quiet>Couldn&apos;t read who reads them. {whyOf(groups.error)}</Quiet>}
    </section>
  );
}

const few = 3;
function Lane({ topic, on, heard }: { topic: string; on: readonly Group[]; heard: boolean }) {
  const { id } = useOpenStream();
  const { value } = useTopic(id, topic);
  const newest = value && Math.max(0, ...value.partition_stats.map((p) => p.max_timestamp ?? 0));
  const each = on
    .map((g) => ({ g, lag: g.on.find((t) => t.topic === topic)!.lag, how: standing(g) }))
    // One that nobody has used for days isn't somebody who's behind.
    .filter((x) => x.how.says !== "Not in use")
    .sort((a, b) => b.lag - a.lag);
  const late = each.filter((x) => x.how.bad && x.lag);
  const near = each.filter((x) => !late.includes(x));
  const top = late[0];
  const busy = each.find((x) => x.lag);
  const says = `${top ? formatCount(top.lag) : ""} behind`;
  // The row is the topic's. What's said of a group that's behind is a link of its own on it.
  const group = top && { place: "groups", item: top.g.id };
  return (
    <li data-late={top ? "" : undefined}>
      <To className="fl-name" change={{ place: "topics", item: topic }}>
        <strong>{topic}</strong>
        <small>{value ? (newest ? `Last message ${since(newest)}` : "No messages yet") : ""}</small>
      </To>
      <span className="fl-lane">
        <i />
        {/* As long in every row: how much it is, is said beside it. */}
        {top && <i data-unread />}
        {top && <b />}
        {!!near.length && <b data-now />}
        {/* The same link as at the end of the row, so it's one stop for the keyboard. */}
        {group && (
          <To change={group} tabIndex={-1} aria-hidden>
            {late.length > 1 ? `${top.g.id} and ${late.length - 1} more` : top.g.id}
          </To>
        )}
        <small>
          {near.slice(0, few).map((n) => n.g.id).join(", ")}
          {near.length > few && ` and ${near.length - few} more`}
        </small>
      </span>
      {group ? (
        <To className="fl-end" data-bad="" change={group} aria-label={`${top.g.id} is ${says}${top.how.since ? `, ${top.how.since}` : ""}`}>
          <span>{says}</span>
          {top.how.since && <small>{top.how.since}</small>}
        </To>
      ) : (
        <span className="fl-end">{!heard ? "" : !each.length ? "Nobody reads it" : busy ? `Reading, ${formatCount(busy.lag)} left` : "Caught up"}</span>
      )}
    </li>
  );
}
