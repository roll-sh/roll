/**
 * What GitHub Actions takes for a workflow in a month, and what the same jobs take on roll.
 * GitHub's prices: https://docs.github.com/en/billing/reference/actions-runner-pricing and
 * https://docs.github.com/en/billing/reference/product-usage-included, read on 1 January 2027.
 * roll's: docs/billing.md, "CI prices".
 */
import { CI_MINUTE } from "@/lib/ci-ran";
import { nextRuns, parseCron } from "./cron";
import { readYaml, YamlError, type Yaml } from "./yaml";

/** Dollars a minute. A job's minutes are rounded up to a whole one. */
export const MACHINES = {
  "linux-1": { name: "Linux, 1 CPU", rate: 0.002 },
  linux: { name: "Linux, 2 CPU", rate: 0.006 },
  "linux-arm": { name: "Linux ARM, 2 CPU", rate: 0.005 },
  windows: { name: "Windows, 2 CPU", rate: 0.01 },
  macos: { name: "macOS, 3 or 4 CPU", rate: 0.062 },
  "linux-4": { name: "Linux, 4 CPU", rate: 0.012, larger: true },
  "linux-8": { name: "Linux, 8 CPU", rate: 0.022, larger: true },
  "linux-16": { name: "Linux, 16 CPU", rate: 0.042, larger: true },
  "macos-large": { name: "macOS, 12 CPU", rate: 0.077, larger: true },
  self: { name: "Your own machine", rate: 0 },
} as const satisfies Record<string, { name: string; rate: number; larger?: boolean }>;
export type Machine = keyof typeof MACHINES;

/** A month's usage in the plan's price, in dollars. Larger machines never count against it. */
export const PLANS = {
  free: { name: "Free", included: 12 },
  pro: { name: "Pro", included: 18 },
  team: { name: "Team", included: 18 },
  enterprise: { name: "Enterprise Cloud", included: 300 },
} as const;
export type PlanId = keyof typeof PLANS;

export interface CiJob {
  name: string;
  machine: Machine;
  /** Copies a run starts: the matrix, counted out. */
  copies: number;
  /** Minutes one copy takes. */
  minutes: number;
  /** The machine as `runs-on` has it. */
  label: string;
}
export interface Workflow {
  name: string;
  jobs: CiJob[];
  /** Runs a month its schedules make, when it has any. */
  scheduled: number | null;
  notes: string[];
}

/** Which of GitHub's machines a label is. Null: a name somebody gave to one of their own. */
export function machineOf(label: string): Machine | null {
  const l = label.toLowerCase();
  if (l === "self-hosted") return "self";
  if (l === "ubuntu-slim") return "linux-1";
  if (/^ubuntu-(latest|\d\d\.\d\d)$/.test(l)) return "linux";
  if (/^ubuntu-\d\d\.\d\d-arm$/.test(l)) return "linux-arm";
  if (/^windows-(latest|\d{4}|11-arm)(-vs\d+)?$/.test(l)) return "windows";
  if (/^macos-.*-large$/.test(l)) return "macos-large";
  if (/^macos-(latest|\d+|\d+-intel|xcode-\d+)$/.test(l)) return "macos";
  return null;
}

type Combo = Record<string, Yaml>;
const isMap = (v: Yaml | undefined): v is { [k: string]: Yaml } => !!v && typeof v === "object" && !Array.isArray(v);
const same = (a: Yaml | undefined, b: Yaml | undefined) => JSON.stringify(a) === JSON.stringify(b);

/** A matrix's jobs, by GitHub's own rules for `include` and `exclude`. Null: it's made while it runs. */
export function combos(matrix: Yaml | undefined): Combo[] | null {
  if (matrix === undefined || matrix === null) return [{}];
  if (!isMap(matrix)) return null;
  const axes = Object.entries(matrix).filter(([k]) => k !== "include" && k !== "exclude");
  if (axes.some(([, v]) => !Array.isArray(v))) return null;
  let out: Combo[] = axes.length ? [{}] : [];
  for (const [k, values] of axes as [string, Yaml[]][]) {
    out = out.flatMap((c) => values.map((v) => ({ ...c, [k]: v })));
    // GitHub stops at 256 jobs a matrix.
    if (out.length > 4096) return null;
  }
  for (const x of Array.isArray(matrix.exclude) ? matrix.exclude : []) if (isMap(x)) out = out.filter((c) => !Object.entries(x).every(([k, v]) => same(c[k], v)));
  const made = out.length;
  for (const inc of Array.isArray(matrix.include) ? matrix.include : []) {
    if (!isMap(inc)) continue;
    // It joins every combination whose own values it leaves alone, and is a job of its own when there's none.
    const fits = out.slice(0, made).filter((c) => Object.entries(inc).every(([k, v]) => !axes.some(([a]) => a === k) || same(c[k], v)));
    if (fits.length) for (const c of fits) Object.assign(c, inc);
    else out.push({ ...inc });
  }
  return out.length ? out : [{}];
}

const DEFAULT_MINUTES = 4;

export function readWorkflow(text: string, now: number): Workflow | { error: string; line?: number } {
  let y: Yaml;
  try {
    y = readYaml(text);
  } catch (e) {
    return e instanceof YamlError ? { error: e.message, line: e.line } : { error: "I can’t read this as YAML." };
  }
  if (!isMap(y) || !isMap(y.jobs)) return { error: "There’s no jobs: in this. Paste a whole file from .github/workflows." };
  const notes: string[] = [];
  const jobs: CiJob[] = [];
  for (const [id, j] of Object.entries(y.jobs)) {
    if (!isMap(j)) continue;
    if (typeof j.uses === "string") {
      notes.push(`${id} runs another workflow (${j.uses}). Paste that one to count its jobs.`);
      continue;
    }
    const all = combos(isMap(j.strategy) ? j.strategy.matrix : undefined);
    if (!all) notes.push(`${id}’s matrix is made while it runs, so it counts as one job here. Set how many it usually is.`);
    const groups = new Map<string, number>();
    for (const c of all ?? [{}]) {
      const runs = isMap(j["runs-on"]) ? (j["runs-on"].labels ?? j["runs-on"].group ?? "") : (j["runs-on"] ?? "");
      const label = (Array.isArray(runs) ? runs : [runs]).map((l) => String(l).replace(/\$\{\{\s*matrix\.([\w-]+)\s*\}\}/g, (whole, k: string) => (c[k] === undefined ? whole : String(c[k]))));
      const shown = label.find((l) => l === "self-hosted") ?? label.join(", ");
      groups.set(shown, (groups.get(shown) ?? 0) + 1);
    }
    for (const [label, copies] of groups) {
      const machine = machineOf(label);
      if (!machine) notes.push(label ? `${id} runs on “${label}”, a name of your own. It counts as Linux with 2 CPU until you pick its machine.` : `${id} has no runs-on.`);
      jobs.push({ name: groups.size > 1 ? `${id} (${label})` : id, machine: machine ?? "linux", copies, minutes: DEFAULT_MINUTES, label });
    }
  }
  if (!jobs.length) return { error: notes[0] ?? "No job in this workflow." };
  const on = y.on;
  const schedule = isMap(on) && Array.isArray(on.schedule) ? on.schedule : [];
  let scheduled: number | null = null;
  for (const s of schedule) {
    const cron = isMap(s) && typeof s.cron === "string" ? parseCron(s.cron) : null;
    // 30 days from now, as the bill's own month is.
    if (cron && "fields" in cron) scheduled = (scheduled ?? 0) + nextRuns(cron, "UTC", now, 9000).filter((r) => r.at <= now + 30 * 86_400_000).length;
  }
  return { name: typeof y.name === "string" ? y.name : "", jobs, scheduled, notes };
}

// The bill

export interface Bill {
  lines: { job: CiJob; /** Minutes a month, as they're billed. */ minutes: number; usd: number }[];
  before: number;
  included: number;
  total: number;
}

const cents = (n: number) => Math.round(n * 1e6) / 1e6;

export function onGitHub(jobs: readonly CiJob[], runs: number, plan: PlanId, open = false): Bill {
  const lines = jobs.map((job) => {
    const m = MACHINES[job.machine];
    const minutes = Math.ceil(job.minutes) * job.copies * runs;
    // Public repositories pay nothing for the standard machines, and everybody pays for the larger ones.
    return { job, minutes, usd: open && !("larger" in m) ? 0 : cents(minutes * m.rate) };
  });
  const before = cents(lines.reduce((a, l) => a + l.usd, 0));
  const counts = lines.reduce((a, l) => a + ("larger" in MACHINES[l.job.machine] ? 0 : l.usd), 0);
  const included = cents(Math.min(counts, PLANS[plan].included));
  return { lines, before, included, total: cents(before - included) };
}

/** roll's machine in place of GitHub's, and its CPUs. Nothing else moves: roll has Linux on x64, with Ubuntu 24.04. */
const ON_ROLL: Partial<Record<Machine, { runsOn: string; cpu: number }>> = { "linux-1": { runsOn: "roll-1", cpu: 1 }, linux: { runsOn: "roll", cpu: 2 }, "linux-4": { runsOn: "roll-4", cpu: 4 }, "linux-8": { runsOn: "roll-8", cpu: 8 }, "linux-16": { runsOn: "roll-16", cpu: 16 } };
export const rollMachine = (j: CiJob) => (/^ubuntu-(?!24\.04$)\d\d\.\d\d$/.test(j.label) ? null : (ON_ROLL[j.machine] ?? null));

/** roll's plans: their price, and the minutes of two CPUs and the usage in it, a month (docs/billing.md). Free stops when its minutes are used up. */
const ROLL_PLANS = [
  { name: "Free", price: 0, minutes: 2_000, usage: 0 },
  { name: "Pro", price: 20, minutes: 4_000, usage: 20 },
  { name: "Team", price: 100, minutes: 20_000, usage: 100 },
  { name: "Scale", price: 500, minutes: 100_000, usage: 500 },
] as const;

export interface RollBill {
  lines: { job: CiJob; minutes: number; usd: number; runsOn: string | null }[];
  /** What the jobs that can't move still cost on GitHub, after its included usage. */
  stays: number;
  /** roll's price for the jobs that move, before anything comes off. */
  moved: number;
  /** Minutes of two CPUs they come to. */
  minutes: number;
  /** The cheapest of roll's plans for that, and what it comes to with the plan's own price. */
  plan: (typeof ROLL_PLANS)[number];
  atRoll: number;
  total: number;
}
export function onRoll(jobs: readonly CiJob[], runs: number, plan: PlanId, open = false): RollBill {
  const lines = jobs.map((job) => {
    const to = rollMachine(job);
    const minutes = job.minutes * job.copies * runs;
    return { job, minutes, usd: to ? cents(minutes * (to.cpu / 2) * CI_MINUTE) : 0, runsOn: to?.runsOn ?? null };
  });
  const stays = onGitHub(jobs.filter((j) => !rollMachine(j)), runs, plan, open).total;
  const minutes = lines.reduce((a, l) => a + (l.runsOn ? (l.minutes * rollMachine(l.job)!.cpu) / 2 : 0), 0);
  const [best] = ROLL_PLANS.filter((p) => p.price || minutes <= p.minutes)
    .map((p) => ({ plan: p, usd: p.price + Math.max(0, Math.max(0, minutes - p.minutes) * CI_MINUTE - p.usage) }))
    .sort((a, b) => a.usd - b.usd);
  const atRoll = cents(best!.usd);
  return { lines, stays, moved: cents(lines.reduce((a, l) => a + l.usd, 0)), minutes, plan: best!.plan, atRoll, total: cents(stays + atRoll) };
}

export const usd = (n: number) => `$${n.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;

export const EXAMPLE_WORKFLOW = `name: CI
on:
  pull_request:
  push:
    branches: [main]

jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v6
      - run: npm ci && npm run lint

  test:
    runs-on: \${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, windows-latest]
        node: [22, 24, 26]
    steps:
      - uses: actions/checkout@v6
      - run: npm ci && npm test

  ios:
    runs-on: macos-latest
    steps:
      - uses: actions/checkout@v6
      - run: xcodebuild test -scheme App
`;
/** Minutes the example's jobs take, in their order. */
export const EXAMPLE_MINUTES = [1.2, 3.4, 5.1, 6.5];

/** The example’s jobs, with the minutes each takes. */
export function exampleJobs(now: number): CiJob[] {
  const w = readWorkflow(EXAMPLE_WORKFLOW, now);
  return "jobs" in w ? w.jobs.map((j, i) => ({ ...j, minutes: EXAMPLE_MINUTES[i] ?? j.minutes })) : [];
}
