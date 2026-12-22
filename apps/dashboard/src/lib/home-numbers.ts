/**
 * What Home's numbers are made of: an owner's agent runs and tokens a day (30 days) and what the
 * viewer landed (a year), from the owners' profiles, what was spent a day, from billing, and each
 * bot's days. Only what roll counted: an owner whose usage the viewer can't read adds nothing.
 */
import { useEffect, useRef, useState } from "react";
import { billingApi, type BillingDays } from "./billing-api";
import type { BotsDays } from "./bots-api";
import type { TeamRow } from "./bots-team";
import type { OwnerProfile } from "./code-api";

/** The days the numbers cover. */
export const SPAN = 30;

export interface NumbersDay {
  /** Unix day, UTC. */
  day: number;
  runs: number;
  tokens: number;
  /** Landed by the viewer. */
  landed: number;
  /** Landed for them by an agent. */
  byAgents: number;
}
export interface Numbers {
  /** Oldest first, ending today. */
  days: NumbersDay[];
  models: { model: string; tokens: number }[];
}

export type Metric = "runs" | "tokens" | "landed";
export const METRICS: { key: Metric; label: string }[] = [
  { key: "runs", label: "Agent runs" },
  { key: "tokens", label: "Tokens" },
  { key: "landed", label: "Changes landed" },
];
export const valueOf = (d: NumbersDay, m: Metric) => (m === "landed" ? d.landed + d.byAgents : d[m]);

/** The profiles as one set of days; `mine` is the viewer's own, whose landings count. */
export function numbersOf(profiles: readonly OwnerProfile[], mine: OwnerProfile | null, today: number): Numbers {
  const days = Array.from({ length: SPAN }, (_, i): NumbersDay => ({ day: today - SPAN + 1 + i, runs: 0, tokens: 0, landed: 0, byAgents: 0 }));
  const models = new Map<string, number>();
  for (const p of profiles) {
    if (!p.usage) continue;
    // Both end today.
    const from = p.usage.days.length - SPAN;
    days.forEach((d, i) => {
      const u = p.usage!.days[from + i];
      if (!u) return;
      d.runs += u.runs;
      d.tokens += u.input_tokens + u.output_tokens + u.cached_tokens;
    });
    for (const m of p.usage.models) models.set(m.model, (models.get(m.model) ?? 0) + m.tokens);
  }
  if (mine)
    for (const d of days) {
      const i = d.day - mine.contributions.start;
      d.landed = mine.contributions.landings[i] ?? 0;
      d.byAgents = mine.contributions.agent_landings[i] ?? 0;
    }
  return { days, models: [...models].map(([model, tokens]) => ({ model, tokens })).sort((a, b) => b.tokens - a.tokens) };
}

export const sum = (v: readonly number[]) => v.reduce((a, b) => a + b, 0);

/** The last 7 days against the 7 before, in whole percent; null with nothing to compare with. Today
 *  isn't over, so it isn't in either. */
export function weekChange(days: readonly number[]): number | null {
  const of = (from: number, to: number) => sum(days.slice(from, to));
  const before = of(-15, -8);
  return before > 0 ? Math.round(((of(-8, -1) - before) / before) * 100) : null;
}

/** An axis for values up to `max`: whole, round steps, at most four, the last at or over it. */
export function axis(max: number): number[] {
  const raw = Math.max(1, max) / 3;
  const unit = 10 ** Math.floor(Math.log10(raw));
  const step = Math.max(1, [1, 2, 2.5, 5, 10].map((k) => k * unit).find((s) => s >= raw && Number.isInteger(s)) ?? Math.ceil(raw));
  return Array.from({ length: Math.ceil(Math.max(1, max) / step) + 1 }, (_, i) => i * step);
}

/** An axis in dollars, in steps of whole cents. */
export const dollarAxis = (max: number) => axis(Math.ceil(max * 100)).map((c) => c / 100);

export interface Spend {
  /** Who paid for something, the most first; dollars a day, `SPAN` of them. */
  payers: { key: string; label: string; days: number[] }[];
  /** An account couldn't be read, so it's at least this. */
  partial: boolean;
}

/** The accounts' days as one set; `null` is one that couldn't be read. */
export function spendOfDays(accounts: readonly { label: string; days: BillingDays | null }[], today: number): Spend {
  return {
    payers: accounts
      .flatMap(({ label, days: d }) => (d ? [{ key: d.account, label, days: Array.from({ length: SPAN }, (_, i) => Number(d.usd[today - SPAN + 1 + i - d.start] ?? 0)) }] : []))
      .filter((p) => sum(p.days) > 0)
      .sort((a, b) => sum(b.days) - sum(a.days)),
    partial: accounts.some((a) => !a.days),
  };
}

/** What `owners` spent a day; `undefined` while it's read, `null` where billing is off (`on` false). */
export function useSpend(owners: readonly string[], me: string | null, on: boolean | undefined): Spend | null | undefined {
  const [got, setGot] = useState<{ key: string; spend: Spend }>();
  const key = `${owners.join()}|${me ?? ""}`;
  useEffect(() => {
    if (!owners.length || !on) return;
    let live = true;
    void Promise.all(
      owners.map(async (o) => ({ label: o === me ? "You" : o, days: await billingApi.days(o === me ? "me" : { org: o }).catch(() => null) })),
    ).then((read) => live && setGot({ key, spend: spendOfDays(read, Math.floor(Date.now() / 86_400_000)) }));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, on]);
  return on === false ? null : got?.key === key ? got.spend : undefined;
}

/** `undefined` while it's read. An owner that can't be read is left out; `null` when none could be. */
export function useNumbers(owners: readonly string[], me: string | null): Numbers | null | undefined {
  const [got, setGot] = useState<{ key: string; numbers: Numbers | null }>();
  const key = `${owners.join()}|${me ?? ""}`;
  useEffect(() => {
    if (!owners.length) return;
    let live = true;
    void (async () => {
      const { codeApi } = await import("./code-api");
      const read = await Promise.all(owners.map((o) => codeApi.ownerProfile(o).catch(() => null)));
      if (!live) return;
      const ok = read.filter((p) => p !== null);
      setGot({ key, numbers: ok.length ? numbersOf(ok, read[owners.indexOf(me ?? "")] ?? null, Math.floor(Date.now() / 86_400_000)) : null });
    })().catch(() => live && setGot({ key, numbers: null }));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  return got?.key === key ? got.numbers : undefined;
}

export interface BotDays {
  row: TeamRow;
  /** A day each, `SPAN` of them, today the last. */
  turns: number[];
  minutes: number[];
}

/** The bots that did something in the last 30 days, the busiest first. One read an owner. */
export function useBotDays(rows: readonly TeamRow[]): BotDays[] {
  const [read, setRead] = useState<ReadonlyMap<string, BotsDays>>(new Map());
  const asked = useRef(new Set<string>());
  const owners = [...new Set(rows.map((r) => r.bot.owner))].sort();
  const key = owners.join();
  useEffect(() => {
    for (const o of owners) {
      if (asked.current.has(o)) continue;
      asked.current.add(o);
      void import("./bots-api")
        .then(({ viewerBots }) => viewerBots.days(o))
        .then((d) => setRead((had) => new Map(had).set(o, d)))
        // Left out: nothing here waits on it.
        .catch(() => null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  return rows
    .flatMap((row) => {
      const d = read.get(row.bot.owner)?.bots.find((b) => b.handle === row.bot.handle);
      return d ? [{ row, turns: d.turns, minutes: d.minutes }] : [];
    })
    .sort((a, b) => sum(b.turns) - sum(a.turns));
}
