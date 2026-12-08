/**
 * A person's profile (`/<person>`), as logic: their year a day at a time, which layer of it a
 * calendar shows, streaks, the milestones they've reached and the one they're closest to, and their
 * months of activity by repo. The components in `components/owner/profile*.tsx` draw what this says.
 */

import type { OwnerProfile, ProfileContributions, ProfileMonth, ProfileTotals, RepoCount } from "./code-api";

export const DAY = 86400;

/** What a calendar counts: everything, or one kind. Landings are the person's and their agents'. */
export type Layer = "all" | "landings" | "reviews" | "changes" | "agents";

/**
 * The layers, each kind in its colour (the chart tokens; landings are the accent): the calendar's
 * dots, the activity's icons and bars and the overview's corners all use the same one.
 */
export const LAYERS: { key: Layer; label: string; one: string; many: string; color: string | null }[] = [
  { key: "all", label: "All", one: "contribution", many: "contributions", color: null },
  { key: "landings", label: "Landings", one: "landing", many: "landings", color: "var(--accent)" },
  { key: "reviews", label: "Reviews", one: "review", many: "reviews", color: "var(--viz-2)" },
  { key: "changes", label: "Changes", one: "change opened", many: "changes opened", color: "var(--viz-1)" },
  { key: "agents", label: "By agents", one: "landing by an agent", many: "landings by agents", color: "var(--viz-4)" },
];

export const kindColor = (key: Exclude<Layer, "all">) => LAYERS.find((l) => l.key === key)?.color ?? "var(--fg)";

export interface ProfileDayCount {
  /** Unix day, UTC. */
  day: number;
  /** Landings they wrote themselves. */
  landings: number;
  /** Landings an agent wrote and they landed. */
  agents: number;
  changes: number;
  reviews: number;
}

/** The calendar's days, oldest first. Arrays of different lengths read as zeros past their end. */
export function profileDays(c: ProfileContributions): ProfileDayCount[] {
  const n = Math.max(c.landings.length, c.agent_landings.length, c.changes.length, c.reviews.length);
  return Array.from({ length: n }, (_, i) => ({
    day: c.start + i,
    landings: c.landings[i] ?? 0,
    agents: c.agent_landings[i] ?? 0,
    changes: c.changes[i] ?? 0,
    reviews: c.reviews[i] ?? 0,
  }));
}

/** A year of landings alone (an owner's `merges_yearly`), for a profile whose contributions can't be had. */
export function landingDays(yearly: number[], today: number): ProfileDayCount[] {
  return yearly.map((n, i) => ({ day: today - (yearly.length - 1 - i), landings: n, agents: 0, changes: 0, reviews: 0 }));
}

export function dayValue(d: ProfileDayCount, layer: Layer): number {
  switch (layer) {
    case "all":
      return d.landings + d.agents + d.changes + d.reviews;
    case "landings":
      return d.landings + d.agents;
    case "reviews":
      return d.reviews;
    case "changes":
      return d.changes;
    case "agents":
      return d.agents;
  }
}

/** How full a day's dot is, 0 to 4, against the busiest day shown. */
export function level(value: number, max: number): 0 | 1 | 2 | 3 | 4 {
  if (value <= 0 || max <= 0) return 0;
  return Math.min(4, Math.ceil((value / max) * 4)) as 1 | 2 | 3 | 4;
}

export const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

/** What a day held, in words: `2 landings · 1 review`. Empty for a day with nothing. */
export function dayParts(d: ProfileDayCount): string {
  return [
    d.landings && plural(d.landings, "landing"),
    d.agents && plural(d.agents, "landing by an agent", "landings by agents"),
    d.changes && plural(d.changes, "pull request opened", "pull requests opened"),
    d.reviews && plural(d.reviews, "review"),
  ]
    .filter(Boolean)
    .join(" · ");
}

export interface Streaks {
  /** Days in a row up to today; a day that hasn't had its contribution yet doesn't break it. */
  current: number;
  longest: number;
  /** Whether today already counts. */
  today: boolean;
  active: number;
}

/** Streaks over days that end today (`live`), or over a past year (no current streak). */
export function streaks(days: ProfileDayCount[], live: boolean): Streaks {
  let longest = 0;
  let run = 0;
  let active = 0;
  for (const d of days) {
    const on = dayValue(d, "all") > 0;
    run = on ? run + 1 : 0;
    longest = Math.max(longest, run);
    if (on) active++;
  }
  const last = days[days.length - 1];
  const today = !!last && dayValue(last, "all") > 0;
  let current = 0;
  if (live) {
    for (let i = days.length - (today ? 1 : 2); i >= 0 && dayValue(days[i], "all") > 0; i--) current++;
  }
  return { current, longest, today, active };
}

export type Glyph = "merge" | "streak" | "review" | "change" | "agent";

export interface Milestone {
  id: string;
  glyph: Glyph;
  /** The number on the badge: `1K`, `30`. Empty for a first. */
  mark: string;
  title: string;
  detail: string;
  have: number;
  need: number;
}

const short = (n: number) => (n >= 1000 ? `${n / 1000}K` : String(n));

const LADDERS: { glyph: Glyph; steps: number[]; title: (n: number) => string; detail: (n: number) => string; first: [string, string] }[] = [
  {
    glyph: "merge",
    steps: [1, 10, 100, 1000, 10000],
    title: (n) => `${n.toLocaleString("en-US")} landings`,
    detail: (n) => `Landed ${n.toLocaleString("en-US")} changesets.`,
    first: ["First landing", "Landed a changeset."],
  },
  {
    glyph: "streak",
    steps: [7, 30, 100, 365],
    title: (n) => `${n}-day streak`,
    detail: (n) => `Contributed ${n} days in a row.`,
    first: ["", ""],
  },
  {
    glyph: "review",
    steps: [1, 10, 50, 250],
    title: (n) => `${n} reviews`,
    detail: (n) => `Reviewed ${n} pull requests.`,
    first: ["First review", "Reviewed a pull request."],
  },
  {
    glyph: "change",
    steps: [1, 10, 50, 250],
    title: (n) => `${n} pull requests`,
    detail: (n) => `Opened ${n} pull requests.`,
    first: ["First pull request", "Opened a pull request."],
  },
  {
    glyph: "agent",
    steps: [1, 100, 1000],
    title: (n) => `${n.toLocaleString("en-US")} agent landings`,
    detail: (n) => `Landed ${n.toLocaleString("en-US")} pull requests an agent wrote.`,
    first: ["First agent landing", "Landed a pull request an agent wrote."],
  },
];

/**
 * The milestones reached (the highest step of each ladder) and the one closest to being reached,
 * from all-time totals and the longest streak.
 */
export function milestones(totals: ProfileTotals, longest: number): { earned: Milestone[]; next: Milestone | null } {
  const have: Record<Glyph, number> = {
    merge: totals.landings + totals.agent_landings,
    streak: longest,
    review: totals.reviews,
    change: totals.changes,
    agent: totals.agent_landings,
  };
  const earned: Milestone[] = [];
  let next: Milestone | null = null;
  for (const l of LADDERS) {
    const n = have[l.glyph];
    const make = (step: number): Milestone => ({
      id: `${l.glyph}-${step}`,
      glyph: l.glyph,
      mark: step === 1 ? "" : short(step),
      title: step === 1 ? l.first[0] : l.title(step),
      detail: step === 1 ? l.first[1] : l.detail(step),
      have: Math.min(n, step),
      need: step,
    });
    const reached = l.steps.filter((s) => n >= s).pop();
    if (reached) earned.push(make(reached));
    const ahead = l.steps.find((s) => n < s);
    // The closest one to done is the one worth naming; a ladder not started yet isn't.
    if (ahead && n > 0 && (!next || n / ahead > next.have / next.need)) next = make(ahead);
  }
  return { earned, next };
}

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
export const MON = MONTHS.map((m) => m.slice(0, 3));

/** A unix day as `Aug 14, 2026`. */
export function dayLabel(day: number, year = true): string {
  const d = new Date(day * DAY * 1000);
  return `${MON[d.getUTCMonth()]} ${d.getUTCDate()}${year ? `, ${d.getUTCFullYear()}` : ""}`;
}

/** `2026-12` as `December 2026`. */
export function monthLabel(month: string): string {
  const [y, m] = month.split("-");
  return `${MONTHS[Number(m) - 1] ?? month} ${y}`;
}

export const total = (rows: RepoCount[]) => rows.reduce((s, r) => s + r.count, 0);

/** Rows with the most first, and the repos that can't be named last. */
export function byCount(rows: RepoCount[]): RepoCount[] {
  return [...rows].sort((a, b) => (a.repo === null ? 1 : b.repo === null ? -1 : b.count - a.count || a.repo.localeCompare(b.repo)));
}

/** `in rollhq/clsx`, `in 3 repositories`, `in 2 repositories and private ones`. */
export function inRepos(rows: RepoCount[]): string {
  const named = rows.filter((r) => r.repo !== null);
  const hidden = named.length < rows.length;
  if (named.length === 0) return "in private repositories";
  if (named.length === 1 && !hidden) return `in ${named[0].repo}`;
  return `in ${plural(named.length, "repository", "repositories")}${hidden ? " and private ones" : ""}`;
}

export const monthTotal = (m: ProfileMonth) => total(m.landings) + total(m.changes) + total(m.reviews);

/** The repos a person contributed to in these months, the most first. */
export function contributedTo(months: ProfileMonth[]): { repo: string; count: number }[] {
  const sums = new Map<string, number>();
  for (const m of months) {
    for (const r of [...m.landings, ...m.changes, ...m.reviews]) if (r.repo) sums.set(r.repo, (sums.get(r.repo) ?? 0) + r.count);
  }
  return [...sums].map(([repo, count]) => ({ repo, count })).sort((a, b) => b.count - a.count || a.repo.localeCompare(b.repo));
}

/** A token count as people say it: `38.2M`, `912K`. */
export function tokens(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1e6) return `${(n / 1e3).toFixed(n < 1e4 ? 1 : 0)}K`;
  if (n < 1e9) return `${(n / 1e6).toFixed(n < 1e8 ? 1 : 0)}M`;
  return `${(n / 1e9).toFixed(1)}B`;
}

/** A share as a whole percent that never rounds something to nothing. */
export function percent(part: number, whole: number): number {
  if (whole <= 0 || part <= 0) return 0;
  return Math.max(1, Math.round((part / whole) * 100));
}

export interface UsageSummary {
  runs: number;
  input: number;
  output: number;
  cached: number;
  tokens: number;
  /** Tokens a day, oldest first. */
  daily: { tokens: number; runs: number }[];
}

export function usageSummary(usage: NonNullable<OwnerProfile["usage"]>): UsageSummary {
  const sum = (pick: (d: (typeof usage.days)[number]) => number) => usage.days.reduce((s, d) => s + pick(d), 0);
  const input = sum((d) => d.input_tokens);
  const output = sum((d) => d.output_tokens);
  const cached = sum((d) => d.cached_tokens);
  return {
    runs: sum((d) => d.runs),
    input,
    output,
    cached,
    tokens: input + output + cached,
    daily: usage.days.map((d) => ({ tokens: d.input_tokens + d.output_tokens + d.cached_tokens, runs: d.runs })),
  };
}
