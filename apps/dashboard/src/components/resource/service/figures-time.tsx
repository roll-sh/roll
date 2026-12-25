import { useMemo } from "react";
import { Download } from "lucide-react";
import { appsApi } from "@/lib/apps-api";
import { searchOf } from "../address";
import { as, Chart, type Reading } from "../chart";
import { none } from "../numbers";
import { usePaced, type Pace } from "../pace";
import type { Desk } from "./desk";
import { csvOf } from "./figures";
import { Take } from "./figures-parts";
import { useOverTime, type Figures } from "./figures-read";
import { marksOf } from "./numbers";
import { save } from "./save-file";

const nil = (v: number) => as.rate.read(v);
const READINGS: readonly Reading[] = [
  { key: "latency_p99_ms", name: "Latency p99", ...as.ms, also: { key: "latency_p95_ms", name: "p95" } },
  { key: "cold_starts", name: "Cold starts", whole: true, steps: true, read: nil },
  { key: "cold_start_p95_ms", name: "Waking took", ...as.ms },
  { key: "over_capacity", name: "Found all busy", whole: true, read: nil, hot: (v) => v > 0 },
];
const SENDS: readonly Pace[] = [{ key: "egress_bytes", name: "Traffic out", bytes: true }];
/** What the overview's chart has no room for: the slowest 1 in 100, waking up, being full, and what it sends. */
export function OverTime({ desk, figures }: { desk: Desk; figures: Figures }) {
  const { app, asked, go, project } = desk;
  const { window, of } = useOverTime(desk, figures.at);
  const deploys = app.deploys.value;
  const events = app.events.value;
  const marks = useMemo(
    () => deploys && marksOf(deploys, events ?? [], app.name, (item) => `/dashboard/projects/${project.id}${searchOf({ card: `service:${app.id}`, env: asked.env, place: "deployments", item })}`),
    [deploys, events, app.name, app.id, project.id, asked.env],
  );
  const known = of.value && of.value !== none ? of.value : undefined;
  // A count a step, as it's read; the answer has them a second.
  const counted = useMemo(() => known && { ...known, series: { ...known.series, ...Object.fromEntries((["cold_starts", "over_capacity"] as const).flatMap((k) => (known.series[k] ? [[k, known.series[k]!.map((v) => (v === null ? null : Math.round(v * known.step_s)))]] : []))) } }, [known]);
  const sends = usePaced(known, SENDS);
  const readings = useMemo(() => [...(figures.http ? READINGS : READINGS.filter((r) => r.key.startsWith("cold"))), ...sends], [figures.http, sends]);
  return (
    <div className="an-time">
      <Chart of={{ ...of, value: counted ?? of.value }} readings={readings} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} at={window.at} since={app.env.value!.created_at / 1000} marks={marks} />
      <footer className="an-foot">
        <button type="button" className="an-take" disabled={!known} onClick={() => known && save(`${app.service.value!.name}-${app.name}-${window.range}.csv`, csvOf(known), "text/csv")}>
          <Download />
          Download as CSV
        </button>
        <Take text={appsApi.prometheusUrl(app.id, app.name)}>Copy the address for Prometheus</Take>
      </footer>
    </div>
  );
}
