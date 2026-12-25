import { useState } from "react";
import type { MetricAlert, RouteAlert, Run } from "@/lib/apps-api";
import { Folded, Line, Lines, Pick, Setting } from "../settings";
import { mostFailed, mostOf, USUAL, wrongMetric } from "./alerts-model";
import { Part } from "./alerts-parts";
import type { Desk } from "./desk";
import { useSeries } from "./minutes";
import { numbersAt } from "./numbers";
import { AddForm, Count, Field, Method, Text, Toggle } from "./settings-parts";
import { useNoticed, useSettings } from "./settings-save";

type Alerts = NonNullable<Run["alerts"]>;
const DAY = { range: "24h" } as const;
const small = (n: number) => (n < 10 ? Math.round(n * 10) / 10 : Math.round(n)).toLocaleString("en-US");
/** How near it came, beside the number somebody picks: a limit that's under what's usual would never be quiet. */
const came = (n: number | undefined, unit: string) => (n === undefined ? undefined : `At most ${small(n)}${unit} in the last day`);

/** From when on something counts as wrong. */
export function When({ desk }: { desk: Desk }) {
  const { app, go } = desk;
  const s = useSettings(desk, useNoticed);
  const { run } = s.service;
  const a: Alerts = { ...USUAL, ...run.alerts };
  const may = desk.rights.service;
  const numbers = useSeries(numbersAt(app.id, app.name), DAY, app.site).value;
  const of = numbers?.series ?? {};
  const web = run.type === "web" && !run.tcp && !run.udp;
  const set = (to: Partial<Alerts>, say?: string) => s.start({ alerts: { ...a, ...to } }, say);
  const share = a.slow_pct !== undefined && !a.p95_ms;
  const line = <Count name={share ? "One in twenty is slower than" : "Answers are slower than"} hint={share ? "Used instead of the share above." : came(mostOf(of.latency_p95_ms), " ms")} may={may} value={a.p95_ms || undefined} unit="ms" none="Off" most={600_000} set={(n, say) => void set({ p95_ms: n ?? 0 }, say)} />;
  const own = (a.routes?.length ?? 0) + (a.metrics?.length ?? 0);
  const more = [a.cpu_pct, web && a.capacity_pct, a.anomaly, a.log_match].filter(Boolean).length + own;
  return (
    <Part item="when" title="What counts as a problem" says={s.service.environments.filter((e) => !e.ephemeral).length > 1 && "The same in every environment."}>
      {web && (
        <>
          <Count name="Requests fail" hint={came(mostFailed(of.errors, of.requests, numbers?.step_s ?? 60), "%")} may={may} value={a.error_pct || undefined} unit="%" none="Off" most={100} set={(n, say) => void set({ error_pct: n ?? 0 }, say)} />
          {share ? (
            <>
              <Count name="Answers are slow" hint="Counted over 10 minutes with at least 50 requests. Streams and downloads don't count." may={may} value={a.slow_pct || undefined} unit="%" none="Off" most={100} set={(n, say) => void set({ slow_pct: n ?? 0 }, say)} />
              {!!a.slow_pct && <Count name="An answer is slow after" may={may} value={a.slow_ms! / 1000} unit="seconds" most={600} set={(n, say) => void set({ slow_ms: n! * 1000 }, say)} />}
            </>
          ) : (
            line
          )}
        </>
      )}
      <Count name="Memory is used up to" hint={came(mostOf(of.memory_bytes, of.memory_limit_bytes ?? []), "%")} may={may} value={a.memory_pct || undefined} unit="%" none="Off" most={100} set={(n, say) => void set({ memory_pct: n ?? 0 }, say)} />
      <Folded title="More to watch for" says={more ? `${more} on` : undefined}>
        <Count name="CPU is used up to" hint={came(mostOf(of.cpu_cores, of.cpu_limit_cores ?? []), "%")} may={may} value={a.cpu_pct || undefined} unit="%" none="Off" most={100} set={(n, say) => void set({ cpu_pct: n ?? 0 }, say)} />
        {web && (
          <Count name="Requests find no room" hint={came(mostFailed(of.over_capacity, of.requests, numbers?.step_s ?? 60), "%") ?? "Every instance is busy, and there are as many as there may be."} may={may} value={a.capacity_pct || undefined} unit="%" none="Off" most={100} set={(n, say) => void set({ capacity_pct: n ?? 0 }, say)} />
        )}
        {web && share && line}
        {web && <Toggle name="It isn't as usual" hint="Far fewer requests, more that fail or slower answers than at this hour of the last four weeks." may={may} on={!!a.anomaly} set={(anomaly) => void set({ anomaly })} />}
        <Text name="Its log says" may={may} value={a.log_match} none="Nothing" wrong={(v) => (v.length > 200 ? "Up to 200 letters" : undefined)} save={(v) => void set({ log_match: v ?? undefined })} />
        {a.log_match && <Count name="That often in 5 minutes" may={may} value={a.log_count} unit="times" most={10_000} set={(n, say) => void set({ log_count: n ?? USUAL.log_count }, say)} />}
        {web && <Routes all={a.routes ?? []} may={may} set={(routes) => void set({ routes })} />}
        <Metrics all={a.metrics ?? []} may={may} set={(metrics) => void set({ metrics })} />
      </Folded>
      {web && (
        <Setting
          name="It misses its goal"
          hint={run.slo ? undefined : "How many requests should go well over a month. You hear about it when too many fail to still make it."}
          control={
            <button type="button" className="ls-button" onClick={() => go({ place: "numbers", show: "goal" })}>
              {run.slo ? `${run.slo.objective}%` : may ? "Set one" : "None"}
            </button>
          }
        />
      )}
      <p className="ap-none">A crash loop, a failed deploy, a failed run and a disk that&apos;s 90% full always count.</p>
    </Part>
  );
}

const routeSays = ({ error_pct, p95_ms }: RouteAlert) => [error_pct && `${error_pct}% fail`, p95_ms && `slower than ${p95_ms.toLocaleString("en-US")} ms`].filter(Boolean).join(" or ");
type ListProps<T> = { all: readonly T[]; may: boolean; set: (all: T[]) => void };
/** One route that matters more than the others, such as the checkout. */
function Routes({ all, may, set }: ListProps<RouteAlert>) {
  const [method, only] = useState("");
  if (!may && !all.length) return null;
  return (
    <Setting name="One of its routes">
      {all.length > 0 && (
        <Lines>
          {all.map((r, i) => (
            <Line key={`${r.method ?? ""} ${r.route} ${i}`} label={`Stop watching ${r.route}`} remove={may ? () => set(all.filter((x) => x !== r)) : undefined}>
              <code data-wide>{[r.method, r.route].filter(Boolean).join(" ")}</code>
              <span data-wide>{routeSays(r)}</span>
              <span className="ls-gap" />
            </Line>
          ))}
        </Lines>
      )}
      {may && all.length < 10 && (
        <AddForm
          label="Add a route"
          under="Over five minutes. One of the two is enough."
          save={(said) => {
            const [error_pct, p95_ms] = [Number(said("share")), Number(said("ms"))];
            const route = said("route");
            if (!route.startsWith("/")) return "A route starts with /";
            if (!error_pct && !p95_ms) return "Say how many may fail, or how slow it may be";
            if (all.some((r) => r.route === route && (r.method ?? "") === method)) return "It's watched already";
            set([...all, { route, ...(method && { method }), ...(error_pct && { error_pct }), ...(p95_ms && { p95_ms }) }]);
          }}
        >
          <Method value={method} onChange={only} />
          <Field name="route" says="/checkout" wide autoFocus required />
          <Field name="share" says="5" aria-label="Share that fails, in %" type="number" min={1} max={100} />
          <span>% fail, or slower than</span>
          <Field name="ms" says="800" aria-label="Slower than, in ms" type="number" min={1} max={600_000} />
          <span>ms</span>
        </AddForm>
      )}
    </Setting>
  );
}

const metricSays = ({ above, below, minutes = 3, sum }: MetricAlert) => `${above !== undefined ? `above ${above.toLocaleString("en-US")}` : `below ${(below ?? 0).toLocaleString("en-US")}`}${sum ? ", all instances together" : ""}${minutes > 1 ? `, for ${minutes} minutes` : ""}`;
/** What only the app can count, such as how much waits in its queue. */
function Metrics({ all, may, set }: ListProps<MetricAlert>) {
  const [way, turn] = useState<"above" | "below">("above");
  if (!may && !all.length) return null;
  return (
    <Setting name="Its own numbers">
      {all.length > 0 && (
        <Lines>
          {all.map((m, i) => (
            <Line key={`${m.name} ${i}`} label={`Stop watching ${m.name}`} remove={may ? () => set(all.filter((x) => x !== m)) : undefined}>
              <code data-wide>{m.name}</code>
              <span data-wide>{metricSays(m)}</span>
              <span className="ls-gap" />
            </Line>
          ))}
        </Lines>
      )}
      {may && all.length < 10 && (
        <AddForm
          label="Add a number"
          under="One the app sends or shows, or one that's counted in its log."
          save={(said) => {
            const name = said("name");
            const n = Number(said("n"));
            const no = wrongMetric(name);
            if (no) return no;
            if (said("n") === "" || !Number.isFinite(n)) return "Say from which number on";
            set([...all, { name, [way]: n, minutes: Number(said("minutes")), ...(said("sum") && { sum: true }) }]);
          }}
        >
          <Field name="name" says="queue_depth" wide autoFocus required />
          <Pick label="Which way" value={way} options={[["above", "Above"], ["below", "Below"]] as const} onChange={turn} />
          <Field name="n" says="100" type="number" step="any" />
          <span>for</span>
          <Field name="minutes" says="5" aria-label="For how many minutes" type="number" min={1} max={5} defaultValue={5} required />
          <span>minutes</span>
          <label className="ap-check">
            <input type="checkbox" name="sum" value="1" />
            Add up what each instance has
          </label>
        </AddForm>
      )}
    </Setting>
  );
}
