import { useState } from "react";
import { appsApi, ENV_RUN_FIELDS, type Advice, type Quote, type Reset, type Run } from "@/lib/apps-api";
import { env as envPath } from "@/lib/apps-services";
import { useKnown } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { Folded, Line, Lines, Setting } from "../settings";
import { SizeRange } from "../size-range";
import { money } from "../spend";
import type { Settings } from "./settings-save";
import { AddHours, Count, OneOf, sayHours } from "./settings-parts";
import { envName, memory } from "./words";

/** As the server counts a month (`POST /v1/apps/quote`). */
const MONTH = 730;
const COUNTS = [0, 1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50, 100];
const EACH = [[0.25, 256], [0.5, 512], [1, 1024], [2, 2048], [4, 4096], [8, 8192]] as const;
const CPUS = [0.25, 0.5, 1, 2, 4, 8].map((n) => [n, `${n} CPU`] as const);
const MEMORIES = [256, 512, 1024, 2048, 4096, 8192, 16_384].map((n) => [n, memory(n)] as const);
const SLEEPS = [[60, "1 minute"], [300, "5 minutes"], [600, "10 minutes"], [1800, "30 minutes"], [3600, "1 hour"], [14_400, "4 hours"]] as const;
const PAUSES = [[10, "10 seconds"], [30, "30 seconds"], [60, "1 minute"], [300, "5 minutes"], [0, "Never"]] as const;
/** What the price is counted from. */
const PRICED = ["cpu", "memory_mb", "min_instances", "max_instances", "sidecars"];
const seconds = (list: readonly (readonly [number, string])[], s: number) => (list.some(([v]) => v === s) ? list : [...list, [s, s % 60 ? `${s} seconds` : `${s / 60} minutes`] as const]);
const between = (a: string | number, b: string | number) => (a === b ? String(a) : `${a} to ${b}`);
const saySize = (cpu: number, mb: number) => `${cpu} CPU, ${memory(mb)}`;

/** How many there are and how big each is, with what it can cost at most. */
export function Size({ s }: { s: Settings }) {
  const { run, own, shared, may, size, service, env } = s;
  const { type, min_instances: min, max_instances: max, cpu, memory_mb } = run;
  const [moving, move] = useState<readonly [number, number] | null>(null);
  const { value: price } = useKnown<Quote>(`/v1/apps/quote:${cpu}:${memory_mb}:${JSON.stringify(run.sidecars ?? [])}`, { read: () => appsApi.quote({ ...run, schedule_scale: undefined }) });
  const [low, high] = moving ?? [min, max];
  const month = (n: number) => money(n * MONTH * price!.instance_hour);
  const where = envName(env.name);
  const mine = ENV_RUN_FIELDS.filter((k) => k in own);
  const one = type === "cron" ? "A run has one instance." : run.volume && !run.volume.shared ? "One, as only one can write to its disk." : undefined;
  const least = type === "worker" && !run.scale ? 1 : 0;
  const counts = [...new Set([...COUNTS, min, max])].filter((n) => n >= least).sort((a, b) => a - b);
  // What's live costs what it did until the change is deployed.
  const later = !!moving || (!!env.needs_deploy && !!s.desk.app.pending.value?.run.some((k) => PRICED.includes(k)));
  const cost = price && (
    <span>
      {type === "cron" ? `${money(price.instance_hour)} for each hour it runs` : low ? between(month(low), month(high)) + " a month" : `At most ${month(high)} a month`}
      {later && ", from the next deploy"}
    </span>
  );
  return (
    <>
      {!shared && (
        <Setting
          hint={mine.length ? `${where} has a size of its own.` : `The same as Production, until you change it here.`}
          control={
            mine.length > 0 &&
            may.size && (
              <button type="button" className="ls-button" onClick={() => size(Object.fromEntries(mine.map((k) => [k, null])) as Reset<Run>, `${where} is as big as Production`)}>
                Use Production's
              </button>
            )
          }
        />
      )}
      <Advised s={s} />
      <Setting name="Instances" hint={one ?? (type === "worker" ? "Copies of the app that work side by side." : "Copies of the app. More of them run as more people come.")} control={<b className="ap-size">{one && type !== "cron" ? (min ? "1" : "0 to 1") : one ? "1" : between(low, high)}</b>}>
        {!one && may.size && <SizeRange key={env.name} unit="instances" sizes={counts} min={min} max={max} now={env.instances.length} onMove={move} onChange={(min_instances, max_instances) => size({ min_instances, max_instances: Math.max(1, max_instances) }, `${where} has ${between(min_instances, Math.max(1, max_instances))} ${max_instances > 1 ? "instances" : "instance"}`)} />}
        <p className="ls-under">
          <span>{type === "web" && !low ? "None while nobody asks, so it costs nothing then." : env.instances.length ? `${env.instances.length} now` : ""}</span>
          {cost}
        </p>
      </Setting>
      <OneOf
        name="Each instance"
        may={may.size}
        value={`${cpu} ${memory_mb}`}
        options={(EACH.some(([c, m]) => c === cpu && m === memory_mb) ? [...EACH] : [...EACH, [cpu, memory_mb] as const]).sort((a, b) => a[0] - b[0] || a[1] - b[1]).map(([c, m]) => [`${c} ${m}`, saySize(c, m)] as const)}
        set={(v) => {
          const [c, m] = v.split(" ").map(Number);
          size({ cpu: c, memory_mb: m }, `Each instance has ${saySize(c, m)}`);
        }}
      />
      {type === "web" && !min && <OneOf name="Falls asleep after" hint="Without a request. The next one wakes it." may={may.size} value={run.sleep_after_s || 600} options={seconds(SLEEPS, run.sleep_after_s || 600)} set={(sleep_after_s) => size({ sleep_after_s })} />}
      <Folded title="More about its size">
        <OneOf name="CPU" may={may.size} value={cpu} options={CPUS} set={(v) => size({ cpu: v })} />
        <OneOf name="Memory" may={may.size} value={memory_mb} options={MEMORIES} set={(v) => size({ memory_mb: v })} />
        {type === "web" && (
          <>
            {!min && <OneOf name="Rests after" hint="It keeps its memory, so it goes on at once." may={may.size} value={run.suspend_after_s ?? 30} options={seconds(PAUSES, run.suspend_after_s ?? 30)} set={(suspend_after_s) => size({ suspend_after_s })} />}
            <Count name="Requests at once" hint="More than that on each instance, and another one starts." may={may.size} value={run.concurrency} unit="" none="50" most={1000} set={(concurrency, say) => size({ concurrency }, say)} />
          </>
        )}
      </Folded>
      {type === "web" && <Grows s={s} />}
      {type !== "cron" && !service.run.volume && <Clock s={s} />}
    </>
  );
}

/** What its last week says about its size, with one button to follow it. Nothing once it has that much. */
function Advised({ s: { run, may, size, service, env } }: { s: Settings }) {
  const path = `${envPath(service.id, env.name)}/advice`;
  const { value } = useKnown<{ advice: Advice[] }>(env.active ? path : null, { read: () => callQuiet(path) });
  return value?.advice.map(({ kind, set, saving_usd_month: less }) => {
    const [field, to] = Object.entries(set.run ?? {})[0] ?? [];
    const has = run[field as "cpu"];
    if (typeof to !== "number" || (kind === "min_instances" ? !(has > to) : !(has < to))) return null;
    const [name, hint, verb] = {
      memory: ["It needs more memory", `Last week it came close to its ${memory(run.memory_mb)}. When it needs more than it has, it's stopped.`, `Give it ${memory(to)}`],
      cpu: ["It needs more CPU", "Last week it used nearly all of its CPU when it was busy, so its answers took longer.", `Give it ${to} CPU`],
      max_instances: ["It needs more instances", `Last week requests were turned away, with ${run.max_instances === 1 ? "its one instance" : `all ${run.max_instances} instances`} busy.`, `Allow ${to}`],
      min_instances: ["It could sleep", `Most of last week nobody asked it for anything, and it was kept awake.${less ? ` Asleep it costs about ${money(less)} less a month.` : ""} The next request wakes it.`, "Let it sleep"],
    }[kind];
    return (
      <Setting
        key={kind}
        name={name}
        hint={hint}
        control={
          may.size && (
            <button type="button" className="ls-button" onClick={() => size({ [field]: to }, kind === "min_instances" ? "It sleeps when nobody asks" : kind === "max_instances" ? `There can be ${to} instances` : `Each instance has ${kind === "cpu" ? `${to} CPU` : memory(to)}`)}>
              {verb}
            </button>
          )
        }
      />
    );
  });
}

/** These are the service's, so they're the same everywhere. */
function Grows({ s: { service, may, start } }: { s: Settings }) {
  const r = service.run;
  const set = [r.cpu_target, r.memory_target, r.latency_target_ms].filter(Boolean).length;
  const same = { may: may.service };
  return (
    <Folded title="Also grow with CPU, memory or slow answers" says={set ? undefined : "Off"}>
      <Count {...same} name="When CPU is over" hint="On average, for a minute." value={r.cpu_target} unit="%" none="Off" least={10} most={100} set={(cpu_target, say) => start({ cpu_target }, say)} />
      <Count {...same} name="When memory is over" hint="On average, for a minute." value={r.memory_target} unit="%" none="Off" least={10} most={100} set={(memory_target, say) => start({ memory_target }, say)} />
      <Count {...same} name="When answers are slower than" hint="One in twenty of them." value={r.latency_target_ms} unit="ms" none="Off" least={50} most={60_000} set={(latency_target_ms, say) => start({ latency_target_ms }, say)} />
      <Count {...same} name="Stay awake while CPU is over" hint="For work that goes on after the answer." value={r.busy_cpu} unit="%" none="Off" most={100} set={(busy_cpu, say) => start({ busy_cpu }, say)} />
      <Count {...same} name="Let a request wait" hint="When every instance is busy and there can't be more. After that it's told to come back later." value={r.queue_s} unit="seconds" none="Off" most={60} set={(queue_s, say) => start({ queue_s }, say)} />
    </Folded>
  );
}

function Clock({ s: { service, may, start } }: { s: Settings }) {
  const all = service.run.schedule_scale ?? [];
  const put = (next: typeof all, say?: string) => start({ schedule_scale: next.length ? next : null }, say);
  return (
    <Folded title="More at certain times" says={all.length ? undefined : "Off"}>
      <Setting hint="So they're there before people come. Outside these hours it's as above.">
        {all.length > 0 && (
          <Lines>
            {all.map((f, i) => (
              <Line key={i} remove={may.service ? () => put(all.filter((x) => x !== f)) : undefined} label="Remove these hours">
                <b data-wide>{f.windows.map(sayHours).join(", ")}</b>
                <span className="ls-gap" />
                <span className="ls-less">{f.timezone ?? "UTC"}</span>
                <span>at least {f.min_instances}</span>
              </Line>
            ))}
          </Lines>
        )}
        {may.service && all.length < 10 && (
          <AddHours count="instances" add={(w, timezone, n) => put([...all, { windows: [w], timezone, min_instances: n }], `At least ${n} from ${sayHours(w)}`)}>
            Add hours
          </AddHours>
        )}
      </Setting>
    </Folded>
  );
}
