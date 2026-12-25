import { inWords } from "../nosql/data";
import { storeSays } from "./connectors";
import { agoMs } from "@/lib/time";
import { failureReason, patternList, snapshotRows, type Repository, type SnapshotInfo, type SlmPolicyInfo, type SlmRow, type SmRow, type SnapshotRow } from "@/lib/search-snapshots";

// --- Where copies are kept ----------------------------------------------------------------------

export type Place = { name: string; type: string; /** roll's own, in the cluster's storage. */ roll: boolean; /** Nothing is written there. */ reads: boolean; settings: Record<string, string> };
export const placeOf = (name: string, r: Repository): Place => {
  const settings = Object.fromEntries(Object.entries(r.settings ?? {}).map(([k, v]) => [k, String(v)]));
  return { name, type: r.type, roll: r.type === "s3" && settings.client === "roll", reads: r.type === "url" || settings.readonly === "true", settings };
};
export const called = (p: Place | undefined, name = "") => (p?.roll ? "On roll" : (p?.name ?? name));
/** Its address, as it's written on the thing itself. */
export function whereIs({ roll, type, settings: s }: Place): string {
  if (roll) return "With the cluster";
  const at = (root = "") => [root, s.base_path?.replace(/^\/+|\/+$/g, "")].filter(Boolean).join("/");
  const on = s.endpoint?.replace(/^https?:\/\//, "");
  return type === "s3" ? at(s.bucket) + (on ? ` at ${on}` : "") : type === "gcs" ? at(s.bucket) : type === "azure" ? at(s.container || "elasticsearch-snapshots") : type === "fs" ? (s.location ?? "") : (s.url ?? "");
}

export type Ask = { name: string; says: string; hint?: string; example?: string; optional?: true; secret?: true; long?: true };
/** What roll can write to, and what it needs for that. The names are the engine's. */
export const KINDS: Record<string, { name: string; says: string; asks: readonly Ask[]; more?: readonly Ask[] }> = {
  s3: {
    name: "Amazon S3",
    says: "Or anything that speaks it, such as R2 or MinIO",
    asks: [
      { name: "bucket", says: "Bucket", example: "my-copies" },
      { name: "base_path", says: "Folder", optional: true, example: "search/shop" },
      { name: "region", says: "Region", optional: true, example: "us-east-1" },
      { name: "endpoint", says: "Address", optional: true, hint: "Only when it isn't at Amazon.", example: "https://abc.r2.cloudflarestorage.com" },
      { name: "access_key", says: "Access key" },
      { name: "secret_key", says: "Secret key", secret: true, hint: "One that may list, read, write and delete in this bucket. A secret kept on roll goes by its address, such as roll://production/COPIES_KEY." },
    ],
  },
  gcs: {
    name: "Google Cloud Storage",
    says: "With a service account's key",
    asks: [
      { name: "bucket", says: "Bucket", example: "my-copies" },
      { name: "base_path", says: "Folder", optional: true, example: "search/shop" },
      { name: "credentials_file", says: "The service account's key", secret: true, long: true, hint: "The whole JSON file, as Google gives it." },
    ],
  },
  azure: {
    name: "Azure Blob Storage",
    says: "With an account's key",
    asks: [
      { name: "account", says: "Storage account" },
      { name: "container", says: "Container", example: "my-copies" },
      { name: "base_path", says: "Folder", optional: true, example: "search/shop" },
      { name: "key", says: "Key", secret: true, hint: "One of the account's access keys." },
    ],
  },
};
export const kindOf = (p: Place) => KINDS[p.type]?.name ?? (p.type === "fs" ? "A folder with the cluster" : p.type === "url" ? "An address, only to read" : p.type);

/** `_snapshot/{name}`'s body. What was set some other way stays; what roll doesn't show again isn't kept by itself. */
export function placeBody(type: string, typed: Record<string, string>, reads: boolean, was?: Place): { type: string; settings: Record<string, string> } {
  const { readonly: _, ...kept } = was?.settings ?? {};
  const settings: Record<string, string> = { ...kept, ...typed };
  for (const k of Object.keys(settings)) if (!settings[k]!.trim()) delete settings[k];
  // Others than Amazon's mostly know buckets only by the path.
  if (settings.endpoint && !settings.path_style_access) settings.path_style_access = "true";
  // Said either way: on a branch, not saying it means only reading.
  if (reads || was?.reads) settings.readonly = String(reads);
  return { type, settings };
}

/** Why a bucket can't be used, without the engine's own names for where it looked. */
export const noBucket = (said: string, bucket: string) => storeSays(said, bucket) || said.replace(/^\[[^\]]*\] path \[[^\]]*\] is not accessible on master node: /, "").replace(/^\[[^\]]*\] (?=reading )/, "");
export const holds = (p: Pick<Place, "settings">) => p.settings.bucket ?? p.settings.container ?? "";

// --- Copies -------------------------------------------------------------------------------------

export type Copy = SnapshotRow & { /** What each index takes, where the engine says it. */ sizes: Record<string, number> };
export function copiesOf(repository: string, list: readonly SnapshotInfo[]): Copy[] {
  const sizes = new Map(list.map((s) => [s.snapshot, Object.fromEntries(Object.entries(s.index_details ?? {}).map(([i, d]) => [i, d.size_in_bytes ?? 0]))]));
  return snapshotRows({ [repository]: [...list] }).map((s) => ({ ...s, sizes: sizes.get(s.name) ?? {} }));
}
/** Named by where it is and what it's called, as it stands in the address. */
export const keyOf = (s: Pick<SnapshotRow, "repository" | "name">) => `${s.repository}/${s.name}`;
export const running = (s: SnapshotRow) => s.state === "IN_PROGRESS";
export function saysOf(s: SnapshotRow): { says: string; bad?: true; busy?: true } {
  if (running(s)) return { says: "Being taken", busy: true };
  if (s.state === "SUCCESS") return { says: "" };
  return s.state === "PARTIAL" ? { says: "Not all of it", bad: true } : { says: "Failed", bad: true };
}
export const tookOf = (ms: number | null) => (ms === null ? "" : ms < 1000 ? "under 1 s" : ms < 90_000 ? `${Math.round(ms / 1000)} s` : `${Math.round(ms / 60_000)} min`);

/** Which names patterns reach, as the engine reads them: `-` takes out what came before. */
export function reached(patterns: readonly string[], names: readonly string[]): string[] {
  if (!patterns.length) return [...names];
  let out: string[] = [];
  for (const p of patterns) {
    const not = p.startsWith("-") && out.length > 0;
    const parts = (not ? p.slice(1) : p).split("*").map((t) => t.replace(/[.+?^${}()|[\]\\]/g, "\\$&"));
    const is = new RegExp(`^${parts.join("[^]*?")}$`);
    out = not ? out.filter((n) => !is.test(n)) : [...out, ...names.filter((n) => is.test(n) && !out.includes(n))];
  }
  return out;
}
export const patterns = (text: string) => patternList(text).filter((p) => p !== "*" && p !== "_all");
export const reachSays = (list: readonly string[]) => (list.length ? list.join(", ") : "Every index");

// --- Taken by themselves ------------------------------------------------------------------------

export type When = { every: "hour" | "day" | "week" | "own"; /** "01:30" */ at: string; /** 0 is Sunday. */ day: number; cron: string };
export const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"] as const;
const two = (n: number | string) => String(n).padStart(2, "0");
const NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];

/** A schedule read back from its cron: Elasticsearch's has seconds and counts days from 1, OpenSearch's is Unix's. */
export function whenOf(cron: string, seconds: boolean): When {
  const own: When = { every: "own", at: "02:00", day: 0, cron };
  const f = cron.trim().split(/\s+/);
  if (seconds && (f.length < 6 || f.length > 7 || (f[6] ?? "*") !== "*" || f.shift() !== "0")) return own;
  if (!seconds && f.length !== 5) return own;
  const [min, hour, dom, month, dow] = f as [string, string, string, string, string];
  const any = (v: string) => v === "*" || v === "?";
  if (!/^\d+$/.test(min) || month !== "*" || !any(dom)) return own;
  if (any(hour) && any(dow)) return { ...own, every: "hour", at: `00:${two(min)}` };
  if (!/^\d+$/.test(hour)) return own;
  const at = `${two(hour)}:${two(min)}`;
  if (any(dow)) return { ...own, every: "day", at };
  const day = NAMES.indexOf(dow.toUpperCase()) >= 0 ? NAMES.indexOf(dow.toUpperCase()) : /^\d$/.test(dow) ? (seconds ? Number(dow) - 1 : Number(dow) % 7) : -1;
  return day >= 0 && day < 7 ? { ...own, every: "week", at, day } : own;
}
export function cronOf({ every, at, day, cron }: When, seconds: boolean): string {
  if (every === "own") return cron.trim();
  const [h, m] = at.split(":").map(Number) as [number, number];
  const hour = every === "hour" ? "*" : h;
  const week = every === "week";
  return seconds ? `0 ${m} ${hour} ${week ? "?" : "*"} * ${week ? NAMES[day] : "?"}` : `${m} ${hour} * * ${week ? day : "*"}`;
}
export function whenSays(w: When, zone = "UTC"): string {
  if (w.every === "hour") return "Every hour";
  if (w.every === "own") {
    const interval = /^(\d+)([mhd])$/.exec(w.cron.trim());
    return interval ? `Every ${inWords(Number(interval[1]) * { m: 60, h: 3600, d: 86_400 }[interval[2] as "m" | "h" | "d"])}`.replace(/^Every 1 /, "Every ") : `On its own schedule, ${w.cron}`;
  }
  return `${w.every === "day" ? "Every day" : `Every ${DAYS[w.day]}`} at ${w.at} ${zone}`;
}

export type Keeps = { /** "30d"; empty for good. */ age: string; least: string; most: string };
export function keepSays({ age, least, most }: Keeps): string {
  const days = /^(\d+)d$/.exec(age);
  const for_ = days ? `${days[1]} ${days[1] === "1" ? "day" : "days"}` : age;
  if (!age && !most) return "Kept for good";
  const words = [age && `kept ${for_}`, most && (age ? `${most} at most` : `the last ${most} are kept`), least && Number(least) > 1 && `the last ${least} always`].filter(Boolean).join(", ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

const AGE = { d: 86_400_000, h: 3_600_000, m: 60_000, s: 1000 } as const;
const lasts = (age: string) => (/^\d+[dhms]$/.test(age) ? parseInt(age) * AGE[age.at(-1) as keyof typeof AGE] : Infinity);
/** Fewer copies are kept than before, or for less long. */
export const keepsLess = (was: Keeps, now: Keeps) => !!(now.age || now.most) && (lasts(now.age) < lasts(was.age) || (Number(now.most) || Infinity) < (Number(was.most) || Infinity) || (Number(now.least) || 0) < (Number(was.least) || 0));
/** How many of a schedule's copies it deletes when it next tidies up. `least`: how many the engine always keeps when nothing is said. */
export function outlived(copies: readonly Pick<Copy, "state" | "startMs">[], { age, most, least }: Keeps, usual: number, now: number): number {
  const whole = copies.filter((s) => s.state === "SUCCESS").sort((a, b) => (b.startMs ?? 0) - (a.startMs ?? 0));
  return whole.filter((s, i) => i >= (Number(most) || Infinity) || (i >= (Number(least) || usual) && s.startMs !== null && now - s.startMs > lasts(age))).length;
}

export type Plan = {
  id: string;
  into: string;
  indexes: string[];
  when: When;
  zone: string;
  keeps: Keeps;
  /** Templates, pipelines and settings too. */
  global: boolean;
  /** Paused by somebody: only OpenSearch can. */
  off?: boolean;
  /** It came with the branch, which leaves it to its parent. */
  inherited?: boolean;
  busy?: boolean;
  last?: { at: number; copy?: string; wrong?: string };
  next?: number;
  raw: SlmRow | SmRow;
};
const listed = (v: string | string[] | undefined) => (Array.isArray(v) ? v : patternList(v ?? "")).filter((p) => p !== "*" && p !== "_all");

export function slmPlan(row: SlmRow): Plan {
  const { policy: p, last_success: ok, last_failure: no, next_execution_millis: next, in_progress } = row.info;
  const wrong = row.failing ? failureReason(no!.details) : "";
  const inherited = row.failing && /inherited from the parent/.test(wrong) && !next;
  return {
    id: row.id,
    into: p.repository,
    indexes: listed(p.config?.indices),
    when: whenOf(p.schedule, true),
    zone: "UTC",
    keeps: { age: p.retention?.expire_after ?? "", least: p.retention?.min_count?.toString() ?? "", most: p.retention?.max_count?.toString() ?? "" },
    global: p.config?.include_global_state ?? true,
    inherited,
    busy: !!in_progress,
    last: inherited ? undefined : row.failing ? { at: no!.time, wrong: wrong || "It couldn't be taken" } : ok && { at: ok.time, copy: ok.snapshot_name },
    next,
    raw: row,
  };
}
export function smPlan(row: SmRow): Plan {
  const p = row.doc.sm_policy;
  const { creation, deletion } = row.explain ?? {};
  const cron = p.creation?.schedule.cron;
  const done = creation?.latest_execution;
  const keeps = p.deletion?.condition;
  const failed = done && ["FAILED", "RETRYING", "TIME_LIMIT_EXCEEDED"].includes(done.status);
  const said = (done?.info?.cause || done?.info?.message || "").replace(/^\[[^\]]*\]:\s*/, "");
  return {
    id: row.name,
    into: p.snapshot_config.repository,
    indexes: listed(p.snapshot_config.indices),
    when: whenOf(cron?.expression ?? "", false),
    zone: cron?.timezone ?? "UTC",
    keeps: { age: keeps?.max_age ?? "", least: keeps?.min_count?.toString() ?? "", most: keeps?.max_count?.toString() ?? "" },
    global: String(p.snapshot_config.include_global_state ?? "true") === "true",
    off: p.enabled === false,
    busy: creation?.current_state === "CREATING" || deletion?.current_state === "DELETING",
    last: done && { at: done.end_time ?? done.start_time, ...(failed ? { wrong: said || "It couldn't be taken" } : { copy: creation?.started?.at(-1) }) },
    next: creation?.trigger?.time ?? undefined,
    raw: row,
  };
}

/** How one is doing, in a few words. */
export function planSays(p: Plan, now = Date.now()): { says: string; bad?: true; busy?: true } {
  if (p.inherited) return { says: "Not on this branch" };
  if (p.off) return { says: "Paused" };
  if (p.busy) return { says: "Taking one", busy: true };
  if (p.last?.wrong) return { says: `Failed ${agoMs(p.last.at, now)}`, bad: true };
  if (p.last) return { says: `Taken ${agoMs(p.last.at, now)}` };
  return { says: p.next ? `First in ${inWords(Math.max(60, (p.next - now) / 1000), 1)}` : "Not taken yet" };
}
/** The same, where its bucket or the whole cluster keeps it from taking one. */
export function planStands(p: Plan, into: Place | undefined, stopped: boolean, now = Date.now()): ReturnType<typeof planSays> {
  if (p.off || p.busy || p.inherited) return planSays(p, now);
  if (!into) return { says: "Its bucket is gone", bad: true };
  if (into.reads) return { says: "Its bucket is only read", bad: true };
  return stopped ? { says: "Stopped" } : planSays(p, now);
}
/** Where a new one goes when nobody chose: a bucket of one's own before roll's, that's what one is added for. Never one that's only read. */
export const usual = (places: readonly Place[], chosen?: string) => {
  const all = places.filter((p) => !p.reads);
  return (all.find((p) => p.name === chosen) ?? all.find((p) => !p.roll) ?? all[0])!.name;
};

export type Typed = Pick<Plan, "id" | "into" | "indexes" | "when" | "zone" | "keeps" | "global">;
/** What `_slm/policy/{id}` is given. What was set some other way stays. */
export function slmBody(t: Typed, was?: SlmPolicyInfo["policy"]) {
  const { age, least, most } = t.keeps;
  const retention = { ...(age && { expire_after: age }), ...(least && { min_count: Number(least) }), ...(most && { max_count: Number(most) }) };
  return {
    name: was?.name ?? `<${t.id}-{now/d}>`,
    schedule: cronOf(t.when, true),
    repository: t.into,
    config: { ...was?.config, indices: t.indexes.length ? t.indexes : ["*"], include_global_state: t.global },
    ...(Object.keys(retention).length && { retention }),
  };
}
/** What `_plugins/_sm/policies/{name}` is given. It deletes right after it takes one, as when it was made elsewhere unless that has a time of its own. */
export function smBody(t: Typed, was?: SmRow["doc"]["sm_policy"]) {
  const { age, least, most } = t.keeps;
  const schedule = { cron: { expression: cronOf(t.when, false), timezone: t.zone } };
  const condition = { ...(age && { max_age: age }), ...(least && { min_count: Number(least) }), ...(most && { max_count: Number(most) }) };
  const same = JSON.stringify(was?.deletion?.schedule) === JSON.stringify(was?.creation?.schedule);
  return {
    ...(was?.description && { description: was.description }),
    ...(was?.enabled === false && { enabled: false }),
    creation: { ...was?.creation, schedule },
    ...((age || most) && { deletion: { ...was?.deletion, schedule: was?.deletion && !same ? was.deletion.schedule : schedule, condition } }),
    snapshot_config: { ...was?.snapshot_config, repository: t.into, indices: t.indexes.length ? t.indexes.join(",") : "*", include_global_state: String(t.global) },
  };
}
/** Why it can't be saved yet. */
export function planWrong(t: Typed, others: readonly string[], seconds: boolean): string {
  if (!/^[a-z0-9][a-z0-9._-]*$/.test(t.id)) return "Give it a name of small letters, digits, dots, dashes and underscores.";
  if (others.includes(t.id)) return `There's a schedule called ${t.id} already.`;
  if (t.when.every === "own") {
    const f = t.when.cron.trim().split(/\s+/).length;
    if (seconds ? !(f === 6 || f === 7 || /^\d+[mhd]$/.test(t.when.cron.trim())) : f !== 5) return seconds ? "A schedule of its own has six parts: second, minute, hour, day, month and weekday. Or a length of time, such as 30m." : "A schedule of its own has five parts: minute, hour, day, month and weekday.";
  }
  const { age, least, most } = t.keeps;
  if (age && !/^\d+[dhms]$/.test(age)) return "How long they're kept is a number of days, such as 30d.";
  if (least && most && Number(most) < Number(least)) return "It can't keep fewer at most than it always keeps.";
  return "";
}
