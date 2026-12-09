import { useState } from "react";
import { cronShape, cronText } from "@/lib/automations-ui";
import { field as fieldClass } from "../settings-ui";
import { cn, Segmented } from "../ui";
import { Picker, type PickerOption } from "../ui/picker";
import { NumberField, SizedSelect } from "./shared";

/**
 * When something runs on a schedule, as a person sets it (docs/code/automations-ui.md): how often
 * (hourly, daily, weekdays, weekly, or a cron line), at what time, on which day, in which time zone,
 * and under it the schedule in words ("Every weekday at 09:00, Europe/Berlin"). An automation's
 * schedule trigger and a bot's scheduled asks (docs/code/bots.md §11) both use it.
 */
export function ScheduleField({ cron, timezone, onChange, error }: { cron: string; timezone: string; onChange: (v: { cron: string; timezone: string }) => void; error?: string | null }) {
  const [custom, setCustom] = useState(false);
  const p = presetOf(cron);
  const preset: Preset = custom ? "custom" : p.preset;
  const words = cronText(cron);
  const err = error ?? (preset === "custom" ? cronShape(cron) : null);
  const set = (c: string) => onChange({ cron: c, timezone });
  return (
    <div className="space-y-3">
      <Segmented label="How often" value={preset} onChange={(v) => (setCustom(v === "custom"), v !== "custom" && set(cronFor(v, p.time, p.day, cron)))} options={PRESETS} />
      <div className="flex flex-wrap items-center gap-2">
        {preset === "weekly" && (
          <SizedSelect
            width="w-36"
            label="Day"
            value={p.day}
            onChange={(day) => set(cronFor("weekly", p.time, day, cron))}
            options={["1", "2", "3", "4", "5", "6", "0"].map((d) => ({ value: d, label: ["Sundays", "Mondays", "Tuesdays", "Wednesdays", "Thursdays", "Fridays", "Saturdays"][Number(d)] }))}
          />
        )}
        {(preset === "daily" || preset === "weekdays" || preset === "weekly") && (
          <input type="time" aria-label="At" value={p.time} onChange={(e) => e.target.value && set(cronFor(preset, e.target.value, p.day, cron))} className={cn(fieldClass, "w-[10rem] font-mono text-[12.5px]")} />
        )}
        {preset === "hourly" && (
          <label className="flex items-center gap-2 text-[12.5px] text-muted">
            at minute
            <NumberField min={0} max={59} aria-label="Minute" value={Number(p.time.split(":")[1])} onChange={(n) => n !== null && set(`${n} * * * *`)} className={cn(fieldClass, "w-16 font-mono text-[12.5px]")} />
          </label>
        )}
        {preset === "custom" && <input aria-label="Cron" value={cron} onChange={(e) => set(e.target.value)} placeholder="*/30 9-17 * * 1-5" className={cn(fieldClass, "w-52 font-mono text-[12.5px]", err && "border-danger/50")} />}
        <Picker label="Time zone" searchPlaceholder="Find a city or zone…" recents="timezones" className="w-56" value={timezone} onChange={(tz) => tz && onChange({ cron, timezone: tz })} options={zoneOptions(timezone)} />
      </div>
      {err ? <p className="text-[11.5px] text-danger">{err}</p> : <p className="text-[11.5px] text-subtle">{words ? `${words}, ${timezone.replace(/_/g, " ")}` : <span className="font-mono">{cron}</span>}</p>}
    </div>
  );
}

const PRESETS = [
  { value: "hourly", label: "Hourly" },
  { value: "daily", label: "Daily" },
  { value: "weekdays", label: "Weekdays" },
  { value: "weekly", label: "Weekly" },
  { value: "custom", label: "Custom" },
] as const;
type Preset = (typeof PRESETS)[number]["value"];

function presetOf(cron: string): { preset: Preset; time: string; day: string } {
  const p = cron.trim().split(/\s+/);
  const [m, h, dom, mon, dow] = p.length === 6 ? p.slice(1) : p;
  const time = /^\d+$/.test(m ?? "") && /^\d+$/.test(h ?? "") ? `${h.padStart(2, "0")}:${m.padStart(2, "0")}` : "09:00";
  if (p.length === 5 && dom === "*" && mon === "*") {
    if (/^\d+$/.test(m) && h === "*" && dow === "*") return { preset: "hourly", time, day: "1" };
    if (/^\d+$/.test(m) && /^\d+$/.test(h)) {
      if (dow === "*") return { preset: "daily", time, day: "1" };
      if (dow === "1-5") return { preset: "weekdays", time, day: "1" };
      if (/^[0-6]$/.test(dow)) return { preset: "weekly", time, day: dow };
    }
  }
  return { preset: "custom", time, day: "1" };
}

function cronFor(preset: Preset, time: string, day: string, was: string): string {
  const [h, m] = time.split(":").map((x) => String(Number(x)));
  switch (preset) {
    case "hourly":
      return `${m} * * * *`;
    case "daily":
      return `${m} ${h} * * *`;
    case "weekdays":
      return `${m} ${h} * * 1-5`;
    case "weekly":
      return `${m} ${h} * * ${day}`;
    case "custom":
      return was;
  }
}

function zones(current: string): string[] {
  let all: string[] = [];
  try {
    all = (Intl as unknown as { supportedValuesOf?: (k: string) => string[] }).supportedValuesOf?.("timeZone") ?? [];
  } catch {
    all = [];
  }
  const set = new Set(["UTC", current, ...all]);
  return [...set];
}

/** The zones as a searchable list (400-odd): named by their city with its UTC offset now, grouped by region, the full id searchable. */
function zoneOptions(current: string): PickerOption[] {
  zoneCache ??= new Map();
  const cached = zoneCache.get(current);
  if (cached) return cached;
  const now = new Date();
  // The picked zone and this browser's own come first (the list opened on Africa with Berlin picked).
  const local = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const lead = [...new Set([current, local, "UTC"].filter(Boolean))];
  const options = [...lead, ...zones(current).filter((z) => !lead.includes(z)).sort((a, b) => a.localeCompare(b))]
    .map((z): PickerOption => {
      const cut = z.indexOf("/");
      const hint = offsetOf(z, now);
      const label = cut < 0 ? z : z.slice(cut + 1).replace(/_/g, " ").replace(/\//g, " · ");
      return lead.includes(z) || cut < 0 ? { id: z, label, key: z, hint } : { id: z, label, key: z, hint, group: z.slice(0, cut) };
    });
  zoneCache.set(current, options);
  return options;
}
let zoneCache: Map<string, PickerOption[]> | undefined;

/** "UTC+2", "UTC−3:30" for a zone right now; nothing if the browser can't say. */
function offsetOf(zone: string, at: Date): string | undefined {
  try {
    const part = new Intl.DateTimeFormat("en-US", { timeZone: zone, timeZoneName: "shortOffset" }).formatToParts(at).find((p) => p.type === "timeZoneName")?.value;
    return part?.replace(/^GMT/, "UTC").replace("-", "−").replace(/^UTC$/, "UTC±0");
  } catch {
    return undefined;
  }
}

