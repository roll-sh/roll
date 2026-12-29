/**
 * What Home's numbers are made of: an owner's agent runs and tokens a day (30 days) and what the
 * viewer landed (a year), from the owners' profiles, and each bot's days. Only what roll counted: an
 * owner whose usage the viewer can't read adds nothing. Money is in `home-money.ts`.
 */
import { useEffect, useRef, useState } from "react";
import { subscribeToken } from "./code-token";
import { useKnown, type Heard } from "./known";
import type { BotsDays } from "./bots-api";
import type { TeamRow } from "./bots-team";
import type { OwnerProfile } from "./code-api";

/** The days the numbers cover. */
export const SPAN = 30;
/** The most rows the models take. */
export const MODELS = 5;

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
  /** Everybody's usage was read, so a 0 is one. */
  whole: boolean;
}

export type Metric = "runs" | "tokens" | "landed";
export const METRICS: { key: Metric; label: string }[] = [
  { key: "runs", label: "Agent runs" },
  { key: "tokens", label: "Tokens" },
  { key: "landed", label: "Changes landed" },
];
export const valueOf = (d: NumbersDay, m: Metric) => (m === "landed" ? d.landed + d.byAgents : d[m]);

/** The profiles as one set of days; `mine` is the viewer's own, whose landings count. */
export function numbersOf(profiles: readonly (OwnerProfile | null)[], mine: OwnerProfile | null, today: number): Numbers {
  const days = Array.from({ length: SPAN }, (_, i): NumbersDay => ({ day: today - SPAN + 1 + i, runs: 0, tokens: 0, landed: 0, byAgents: 0 }));
  const models = new Map<string, number>();
  for (const p of profiles) {
    if (!p?.usage) continue;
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
  return { days, models: [...models].map(([model, tokens]) => ({ model, tokens })).sort((a, b) => b.tokens - a.tokens), whole: profiles.every((p) => p?.usage) };
}

export const sum = (v: readonly number[]) => v.reduce((a, b) => a + b, 0);

/** The last 7 days against the 7 before, in whole percent; null with nothing to compare with. Today
 *  isn't over, so it isn't in either. */
export function weekChange(days: readonly number[]): number | null {
  const of = (from: number, to: number) => sum(days.slice(from, to));
  const before = of(-15, -8);
  return before > 0 ? Math.round(((of(-8, -1) - before) / before) * 100) : null;
}

export const EVERY_MS = 5 * 60_000;
/** Every owner's answer. Null when this roll has none of it for anybody here; one that failed is null in it, unless they all did. */
export async function ofEach<T>(owners: readonly string[], ask: (owner: string) => Promise<T>): Promise<(T | null)[] | null> {
  const got = await Promise.all(owners.map((o) => ask(o).then((value) => ({ value }), (error: unknown) => ({ error }))));
  const failed = got.flatMap((g) => ("error" in g ? [g.error] : []));
  if (failed.length < got.length) return got.map((g) => ("value" in g ? g.value : null));
  // roll code's client has an error of its own, so by what it says and not by its class.
  const why = failed.map((e) => e as { status?: number; code?: string }).find((e) => ![403, 404].includes(e.status ?? 0) && e.code !== "billing_off");
  if (why) throw why;
  return null;
}
const today = () => Math.floor(Date.now() / 86_400_000);

/** What `owners` got done. One that can't be read is left out; `null` when none has any here. */
export function useNumbers(owners: readonly string[], me: string | null): Heard<Numbers | null> {
  return useKnown<Numbers | null>(owners.length ? `home/numbers ${owners.join()}|${me ?? ""}` : null, {
    every: EVERY_MS,
    read: async () => {
      const { codeApi } = await import("./code-api");
      const read = await ofEach(owners, (o) => codeApi.ownerProfile(o));
      return read && numbersOf(read, read[owners.indexOf(me ?? "")] ?? null, today());
    },
  });
}

export interface BotDays {
  row: TeamRow;
  /** A day each, `SPAN` of them, today the last. */
  turns: number[];
  minutes: number[];
}

/** What each owner's bots did, as last heard: a Home that comes back has them in its first frame, and asks again. */
let daysHeard: ReadonlyMap<string, BotsDays | null> = new Map();
subscribeToken(() => (daysHeard = new Map()));

/**
 * The bots in `scope` that did something in the last 30 days, the busiest first: undefined until there's an answer about
 * each, and null when there's nothing to show because it couldn't be read. `listed`: `rows` are all of them (`useRoster`'s
 * `read`). One read an owner.
 */
export function useBotDays(rows: readonly TeamRow[], listed: boolean | null, scope: string): BotDays[] | null | undefined {
  const [read, setRead] = useState(daysHeard);
  const [whole, setWhole] = useState<string>();
  const asked = useRef(new Set<string>());
  const owners = [...new Set(rows.map((r) => r.bot.owner))].sort();
  const key = owners.join();
  useEffect(() => {
    for (const o of owners) {
      if (asked.current.has(o)) continue;
      asked.current.add(o);
      void import("./bots-api")
        .then(({ viewerBots }) => viewerBots.days(o))
        // One that can't be read is left out.
        .catch(() => null)
        .then((d) => {
          // One that couldn't be read this time stands as it was heard before.
          daysHeard = new Map(daysHeard).set(o, d ?? daysHeard.get(o) ?? null);
          setRead(daysHeard);
        });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  // Once they stood there, a new bot's days are no reason to take them away.
  if (whole !== scope && listed !== false && owners.every((o) => read.has(o))) setWhole(scope);
  if (whole !== scope) return undefined;
  const days = rows
    .flatMap((row) => {
      const d = read.get(row.bot.owner)?.bots.find((b) => b.handle === row.bot.handle);
      return d ? [{ row, turns: d.turns, minutes: d.minutes }] : [];
    })
    .sort((a, b) => sum(b.turns) - sum(a.turns));
  return days.length || (listed && owners.every((o) => read.get(o))) ? days : null;
}
