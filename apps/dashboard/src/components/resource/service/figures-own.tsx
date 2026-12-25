import { useMemo, useState } from "react";
import { ChevronRight, Search } from "lucide-react";
import type { AppMetrics, AppSeries, Metrics } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { as, Chart, type Reading } from "../chart";
import { Say } from "../states";
import type { Desk } from "./desk";
import { diskSeries, metricName, ownSeries, readOwn, sayDisk, seriesId } from "./figures";
import { Answer, Spark, TurnOn, useMeasure, Where } from "./figures-parts";
import type { Figures } from "./figures-read";

/** How full its disk is, and when it's full. */
export function Disk({ desk, figures, metrics }: { desk: Desk; figures: Figures; metrics: Metrics }) {
  const { volume } = metrics;
  const series = useMemo(() => volume && diskSeries(volume), [volume]);
  const used = desk.app.env.value?.volume_used ?? undefined;
  if (!volume || !series) return <Say title="Its disk isn't measured yet">It&apos;s measured every hour while it runs.</Say>;
  const readings: Reading[] = [{ key: "bytes", name: "Used", ...as.bytes, top: volume.size_gb * 1024 ** 3 }];
  return (
    <>
      <Answer said={sayDisk(volume, used)}>
        {desk.rights.deploy && (
          <Where desk={desk} item="size">
            Make it larger
          </Where>
        )}
      </Answer>
      {volume.points.length > 1 && <Chart of={{ ...figures.metrics, value: series }} readings={readings} pick={() => {}} />}
    </>
  );
}

const SHOWS = { value: "", per_second: "a second", mean: "on average" };
/** What the app counts itself, a line each; the one that's opened is a chart. */
export function OwnOff({ desk }: { desk: Desk }) {
  const { put, busy } = useMeasure(desk);
  return (
    <>
      <TurnOn title="Numbers the app counts itself" may={desk.rights.deploy} busy={busy} on={() => void put({ traces: true }, { traces: false }, "On. It counts from the next deploy")}>
        Orders placed, jobs waiting, whatever it knows. An app with OpenTelemetry sends them by itself once this is on, from the next deploy.
      </TurnOn>
      <p className="an-foot">
        It has them for Prometheus, or only in its log?
        <Where desk={desk} item="counts">
          Read them from there
        </Where>
      </p>
    </>
  );
}
export function Own({ desk, figures, own }: { desk: Desk; figures: Figures; own: AppMetrics }) {
  const { asked, go } = desk;
  const [find, setFind] = useState("");
  if (!own.series.length) return <Say title="There are none yet">{desk.app.env.value?.traces ? "They come when an app with OpenTelemetry sends metrics to the address roll gives it. That's from the first deploy after it was turned on." : "They're read while the app runs, from the first deploy after that was set."}</Say>;
  const words = find.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const found = own.series.filter((s) => words.every((w) => (seriesId(s) + " " + metricName(s.name)).toLowerCase().includes(w)));
  return (
    <>
      <Answer said={{ title: "What the app counts itself" }} />
      {own.series.length > 8 && (
        <label className="ap-find an-own-find">
          <Search />
          <input aria-label="Find a number" placeholder="Find a number" value={find} onChange={(e) => setFind(e.target.value)} />
        </label>
      )}
      <ul className="an-own">
        {found.map((s) => (
          <OwnRow key={seriesId(s)} s={s} step={own.step_minutes} figures={figures} open={asked.item === seriesId(s)} pick={() => go({ item: asked.item === seriesId(s) ? null : seriesId(s) }, true)} />
        ))}
      </ul>
      {!found.length && <p className="ap-none">None is called that.</p>}
      {own.cut && <p className="ap-none">It sends more than {formatCount(own.series.length)}. These are the first.</p>}
      <div className="an-foot">
        <Where desk={desk} item="counts">
          Where they come from
        </Where>
      </div>
    </>
  );
}
function OwnRow({ s, step, figures, open, pick }: { s: AppSeries; step: number; figures: Figures; open: boolean; pick: () => void }) {
  const last = s.points.at(-1)?.[1];
  const series = useMemo(() => ownSeries(s, step), [s, step]);
  const readings = useMemo<Reading[]>(() => [{ key: "value", name: metricName(s.name), read: (v) => readOwn(s, v) }], [s]);
  const [n, unit] = last === undefined ? ["–", ""] : readOwn(s, last);
  return (
    <li data-open={open || undefined}>
      <button type="button" aria-expanded={open} onClick={pick}>
        <ChevronRight />
        <span>
          <strong>{metricName(s.name)}</strong>
          <small>{s.attrs.map((a) => a.value).join(", ") || SHOWS[s.shows]}</small>
        </span>
        <Spark values={series.series.value!} label={`${metricName(s.name)} over time`} />
        <b>
          {n}
          <small>{unit}</small>
        </b>
      </button>
      {open && <Chart of={{ ...figures.own, value: series }} readings={readings} pick={() => {}} />}
    </li>
  );
}
