import { useMemo, useState, type CSSProperties } from "react";
import { Link } from "@/components/link";
import type { CiView } from "@/lib/code-api";
import { formatMs } from "@/lib/ci-runs";
import { formatCount } from "@/lib/format-count";
import { usePageAddress } from "../address";
import { ceiling, lasted, ticks } from "../trace";
import { activityOf, stretch, timeCeiling, whoOf, type Bar } from "./activity";
import type { Pull } from "./data";
import type { Landing, Lane } from "./landings";
import { useNames, Who } from "./line";
import { lasting, spans, type Span } from "./words";
import "../chart.css";

type Measure = {
  id: string;
  name: string;
  of: (b: Bar) => number | null;
  /** The part of it that went wrong. */
  bad?: (b: Bar) => number;
  read: (n: number) => string;
  top: (peak: number) => number;
};
const count = (n: number) => formatCount(Math.round(n));
const landed: Measure = { id: "landed", name: "Landed", of: (b) => b.landed.length, read: count, top: (n) => ceiling(n, "whole") };
const took: Measure = { id: "took", name: "Time to land", of: (b) => b.took, read: (n) => lasted(Math.max(60, n)) || "0", top: timeCeiling };
const people: Measure = { id: "people", name: "People", of: (b) => b.people, read: count, top: (n) => ceiling(n, "whole") };
const deploys: Measure = { id: "deploys", name: "Deploys", of: (b) => b.deploys + b.failed, bad: (b) => b.failed, read: count, top: (n) => ceiling(n, "whole") };

type Props = { landings: readonly Landing[]; pulls: readonly Pull[]; lanes: readonly Lane[]; span: Span; end: number; live: boolean; /** There's more than what was read. */ cut: boolean };

/** How much happened, a bar at a time: what landed, how long it took, who did it, what was deployed. */
export function ActivityChart({ landings, pulls, lanes, span, end, live, cut }: Props) {
  const { asked, go } = usePageAddress();
  const { bars, whole } = useMemo(() => activityOf({ landings, pulls, lanes, span, end }), [landings, pulls, lanes, span, end]);
  const all = lanes.length ? [landed, took, people, deploys] : [landed, took, people];
  const now = all.find((m) => m.id === asked.metric) ?? landed;
  const [on, point] = useState<number>();
  const names = useNames();
  const from = end - spans[span];
  const top = now.top(Math.max(0, ...bars.map((b) => now.of(b) ?? 0)));
  const x = (t: number) => ((t - from) / (end - from)) * 100;
  const picked = on === undefined ? undefined : bars[on];
  return (
    <div className="rc-chart rr-chart">
      <div className="rc-readings">
        <div className="rc-tiles" role="group" aria-label="What the chart shows">
          {all.map((m) => {
            const n = m.of(picked ?? whole);
            const bad = m.bad?.(picked ?? whole);
            return (
              <button key={m.id} aria-pressed={m === now} onClick={() => go({ metric: m === landed ? null : m.id })}>
                <span>{m.name}</span>
                {!!bad && <em data-now="">{bad} failed</em>}
                <i>
                  <b>
                    {n === null ? "–" : m.read(n)}
                    {cut && !picked && m === landed && "+"}
                  </b>
                </i>
              </button>
            );
          })}
        </div>
      </div>
      <div className="rr-plot" onPointerLeave={() => point(undefined)}>
        {[0, 1, 2, 3, 4].map((i) => (
          <div key={i} className="rc-line" style={{ bottom: i * 25 + "%" }}>
            <span>{i ? now.read((top * i) / 4) : "0"}</span>
          </div>
        ))}
        <div role="group" aria-label={`${now.name}, ${lasting[span]}`}>
          {bars.map((b, i) => {
            const n = now.of(b) ?? 0;
            const bad = now.bad?.(b) ?? 0;
            const says = `${stretch(b, span)}: ${now.name} ${now.of(b) === null ? "nothing" : now.read(n)}${bad ? `, ${bad} failed` : ""}`;
            // A bar that has something in it opens that stretch, as long as there's a closer look than this one.
            const near = span === "24h" || !n ? undefined : () => go({ range: "24h", to: b.to >= end && live ? null : String(Math.floor(b.to)) });
            return (
              <button
                key={b.from}
                tabIndex={n ? 0 : -1}
                aria-label={says}
                aria-disabled={!near}
                data-on={i === on || undefined}
                style={{ left: x(b.from) + "%", width: x(b.to) - x(b.from) + "%", "--high": (n / top) * 100 + "%", "--bad": n ? (bad / n) * 100 + "%" : "0%" } as CSSProperties}
                onPointerEnter={() => point(i)}
                onFocus={() => point(i)}
                onBlur={() => point(undefined)}
                onClick={near}
              >
                {n > 0 && <i data-bad={bad > 0 || undefined} />}
              </button>
            );
          })}
        </div>
        {ticks(from, end).map((t) => (
          <span key={t.x} className="rc-tick" style={{ left: t.x * 100 + "%" }}>
            {t.label}
          </span>
        ))}
        {live && (
          <span className="rc-tick" data-last="">
            Now
          </span>
        )}
        {picked && (
          <div className="rr-peek pop" data-flip={x(picked.from) > 55 || undefined} style={{ left: (x(picked.from) + x(picked.to)) / 2 + "%" }}>
            <strong>{stretch(picked, span)}</strong>
            {picked.landed.length ? (
              picked.landed.slice(0, 4).map((l) => (
                <p key={l.id}>
                  <b>{l.title}</b> {names.landed(l)}
                </p>
              ))
            ) : (
              <p>Nothing landed</p>
            )}
            {picked.landed.length > 4 && <p>and {picked.landed.length - 4} more</p>}
          </div>
        )}
      </div>
    </div>
  );
}

/** Who landed how much of what's shown. */
export function WhoLanded({ landed }: { landed: readonly Landing[] }) {
  const names = useNames();
  const all = whoOf(landed);
  if (!all.length) return null;
  return (
    <section>
      <div className="rr-title">
        <h2>Who</h2>
      </div>
      <ul className="rr-bars">
        {all.slice(0, 6).map((w) => (
          <li key={w.who} style={{ "--much": (w.n / all[0].n) * 100 + "%" } as CSSProperties}>
            <Who name={w.who} bot={w.bot} size={18} />
            <span>{names.landed(w.landing)}</span>
            <b>{formatCount(w.n)}</b>
            <i />
          </li>
        ))}
      </ul>
      {all.length > 6 && <p className="rr-quiet">{all.length - 6} more</p>}
    </section>
  );
}

/** How often each check passes and how long it takes, those that fail the most first. */
export function Checks({ of, checks }: { of: string; checks: CiView["checks"] | undefined }) {
  const ran = checks?.filter((c) => c.runs) ?? [];
  if (!ran.length) return null;
  const good = (c: (typeof ran)[number]) => ((c.runs - c.failures) / c.runs) * 100;
  const all = ran.toSorted((a, b) => good(a) - good(b));
  return (
    <section>
      <div className="rr-title">
        <h2>
          Checks <small>all time</small>
        </h2>
        <Link className="rp-place" href={`/${of}/ci`}>
          All runs
        </Link>
      </div>
      <ul className="rr-bars">
        {all.slice(0, 6).map((c) => (
          <li key={c.name} data-check="" style={{ "--much": good(c) + "%" } as CSSProperties}>
            <span title={c.name}>{c.name}</span>
            <small>{c.flaky ? "sometimes fails for no reason" : `about ${formatMs(c.mean_ms)}`}</small>
            {/* 100% only when none ever failed. */}
            <b title={`${formatCount(c.runs - c.failures)} of ${formatCount(c.runs)} passed`}>{c.failures ? Math.min(99, Math.floor(good(c))) : 100}% pass</b>
            <i />
          </li>
        ))}
      </ul>
    </section>
  );
}
