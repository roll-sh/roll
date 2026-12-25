import { useMemo, useState, type PointerEvent } from "react";
import { formatCount } from "@/lib/format-count";
import { ceiling, clockAt, trace } from "../trace";
import type { Mark } from "../chart";
import { Quiet } from "../stream/parts";
import { useFiveMinutes, useOpenHost, type Lately, type Moment } from "./data";
import { allHeaded, headed, many, rate } from "./words";

type Point = Lately[number];
type Line<P> = { name: string; /** Nothing: it isn't known. */ of: (p: P) => number | null };
type Of<P> = { title: string; lines: readonly Line<P>[]; read: (n: number) => string; points: readonly P[]; whole?: boolean; marks?: readonly Mark[]; /** Before there's an answer, or where a queue had nothing in all that time. */ none?: string; /** Said beside its number. */ way?: string; /** Of a time that grows: says how long ago it starts. */ grows?: boolean };

/** The server's own last five minutes of a queue: what waits, and what goes through it. */
export function LastMinutes({ points, stream }: { points: Lately; stream?: boolean }) {
  return (
    <div className="fl-minutes">
      {!stream && <Small title="Waiting" lines={waiting} read={(n) => formatCount(Math.round(n))} points={points} whole />}
      <Small title="A second" lines={stream ? through.slice(0, 1).concat({ name: "Read", of: (p) => p.deliver }) : through} read={rate} points={points} />
    </div>
  );
}
const waiting: readonly Line<Point>[] = [{ name: "", of: (p) => p.ready }];
const through: Line<Point>[] = [
  { name: "In", of: (p) => p.publish },
  { name: "Done", of: (p) => p.ack },
];

const live = {
  in: [{ name: "", of: (p) => p.in }],
  out: [{ name: "", of: (p) => p.out }],
  waiting: [{ name: "", of: (p) => p.waiting }],
} satisfies Record<string, readonly Line<Moment>[]>;
/** Until there's a minute of it the numbers say more than the lines. */
const early = 12;
/** What goes through the whole host and what waits in it, as it happens: for whoever watches while something new goes live. */
export function Live({ marks }: { marks?: readonly Mark[] }) {
  const { id, awake, queues } = useOpenHost();
  const it = useFiveMinutes(id, awake);
  const points = it?.points ?? [];
  const lately = marks?.filter((m) => points[0] && m.at > points[0].t - 5);
  const held = points.filter((p) => p.waiting !== null);
  // Before this page has heard for long enough, each queue's own last minutes say it.
  const way = (held.length > 1 && headed(held[0].waiting!, held.at(-1)!.waiting!, held.at(-1)!.t - held[0].t)) || (queues.value ? allHeaded(queues.value) : undefined);
  const last = lately?.reduce<Mark | undefined>((a, b) => (a && a.at > b.at ? a : b), undefined);
  return (
    <div className="fl-live">
      <div className="fl-minutes" data-live={points.length < early ? "early" : ""}>
        <Small title="In, a second" lines={live.in} read={rate} points={points} marks={lately} none="" grows />
        <Small title="Taken, a second" lines={live.out} read={rate} points={points} marks={lately} none="" grows />
        <Small title="Waiting" lines={live.waiting} read={(n) => formatCount(Math.round(n))} points={points} whole marks={lately} none="" grows way={way} />
      </div>
      <Quiet>
        {it?.since ? `Drawn since ${clockAt(it.since)}, when you opened this page. It grows to five minutes.` : it && "The last five minutes, as they happen."}
        {last && (
          <>
            {" "}
            {clockAt(last.at)}: {last.href ? <a href={last.href}>{last.label}</a> : last.label}
          </>
        )}
      </Quiet>
    </div>
  );
}

/** So many steps of 5 seconds. */
const lengthOf = (steps: number) => (steps < 12 ? many(steps * 5, "second") : many(Math.floor(steps / 12), "minute"));
function Small<P extends { t: number }>({ title, lines, read, points, whole, marks, none = "0", way, grows }: Of<P>) {
  const [at, point] = useState<number>();
  const { top, drawn } = useMemo(() => {
    const all = lines.map((l) => points.map(l.of));
    const top = ceiling(Math.max(0, ...all.flat().map((v) => v ?? 0)), whole ? "whole" : undefined);
    return { top, drawn: all.map((v) => trace(v, top)) };
  }, [lines, points, whole]);
  const p = points[at ?? points.length - 1];
  const said = (l: Line<P>) => {
    if (!p) return none;
    const v = l.of(p);
    return v === null ? "Not known" : read(v);
  };
  const [first, end] = [points[0]?.t ?? 0, points.at(-1)?.t ?? 0];
  const move = (e: PointerEvent) => {
    const { x, width } = e.currentTarget.getBoundingClientRect();
    point(Math.max(0, Math.min(points.length - 1, Math.floor(((e.clientX - x) / width) * points.length))));
  };
  return (
    <figure>
      <figcaption>
        <span>{title}</span>
        {lines.map((l, i) => (
          <b key={l.name} data-second={i ? "" : undefined}>
            {l.name && <small>{l.name}</small>}
            {said(l)}
          </b>
        ))}
        {at !== undefined && p ? <time>{clockAt(p.t)}</time> : grows ? way && <small>{way}</small> : <time>Now</time>}
      </figcaption>
      <div onPointerMove={move} onPointerDown={move} onPointerLeave={() => point(undefined)}>
        <svg viewBox="0 0 1000 100" preserveAspectRatio="none" role="img" aria-label={`${title}, the last ${lengthOf(points.length)}. At most ${read(top)}`}>
          {drawn.map((d, i) => (
            <g key={i} data-second={i ? "" : undefined}>
              {i === 0 && <path d={d.area} data-area="" />}
              <path d={d.line} vectorEffect="non-scaling-stroke" />
            </g>
          ))}
        </svg>
        {marks?.map((m) => (
          <i key={m.at + m.label} data-mark="" title={m.label} style={{ left: ((m.at - first + 5) / (end - first + 5)) * 100 + "%" }} />
        ))}
        {at !== undefined && <i style={{ left: ((at + 0.5) / points.length) * 100 + "%" }} />}
      </div>
      {grows && points.length > 0 && (
        <small className="fl-ago">
          <span>{lengthOf(points.length)} ago</span>
          <span>Now</span>
        </small>
      )}
    </figure>
  );
}
