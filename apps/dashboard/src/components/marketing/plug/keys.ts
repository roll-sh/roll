import { useEffect, useState, useSyncExternalStore } from "react";

/**
 * The page's own small Redis: a few keys, some with a moment they end at, kept in the visitor's
 * browser and nowhere else. Every write is remembered with its moment, which is what "any other
 * second" (second.tsx) goes back through.
 */
export const RIVALS = ["juno", "bit", "nova", "zed", "rex"] as const;
export type Player = (typeof RIVALS)[number] | "you";
export type Scores = Record<Player, number>;

export interface Db {
  name: string;
  presses: number;
  /** When `presses` ends, in Unix ms. */
  pressesEnd: number;
  opened: number;
  openedEnd: number;
  scores: Scores;
  /** How often the plug was pulled. */
  pulls: number;
}

const PLACE = "roll-redis-page";
export const PRESS_MS = 60_000;
export const OPEN_MS = 300_000;
const START: Scores = { juno: 60, bit: 90, nova: 130, zed: 170, rex: 210, you: 0 };
const EMPTY: Db = { name: "", presses: 0, pressesEnd: 0, opened: 0, openedEnd: 0, scores: START, pulls: 0 };
const opened = (now: number) => ({ opened: now, openedEnd: now + OPEN_MS });

/** What was kept from the last visit, if this browser has it. */
function kept(): Db | null {
  try {
    const was = JSON.parse(localStorage.getItem(PLACE) ?? "null") as Db | null;
    return was?.scores && typeof was.name === "string" ? { ...EMPTY, ...was, scores: { ...START, ...was.scores } } : null;
  } catch {
    return null;
  }
}

export class Keys {
  db = EMPTY;
  /** When the page was opened. 0 until the browser has it. */
  born = 0;
  private log: { t: number; db: Db }[] = [];
  private heard = new Set<() => void>();

  /** Starts with what this browser kept. Answers whether somebody came back to a name. */
  open(): boolean {
    const now = Date.now();
    const was = kept();
    this.born = now;
    this.db = was && was.openedEnd > now ? was : { ...(was ?? EMPTY), ...opened(now) };
    this.log = [{ t: now - 1, db: this.db }];
    this.tell();
    return this.db.name !== "";
  }
  write(change: Partial<Db>) {
    this.db = { ...this.db, ...change };
    this.log.push({ t: Date.now(), db: this.db });
    if (this.log.length > 6000) this.log.splice(1, 1000);
    try {
      localStorage.setItem(PLACE, JSON.stringify(this.db));
    } catch {
      // A browser that keeps nothing still plays.
    }
    this.tell();
  }
  /** As if nobody had written anything; how often the plug was pulled stays. */
  clear() {
    this.write({ ...EMPTY, ...opened(Date.now()), pulls: this.db.pulls });
  }
  /** What was in it at a moment. */
  at(t: number): Db {
    let a = 0;
    let b = this.log.length - 1;
    while (a < b) {
      const m = (a + b + 1) >> 1;
      if (this.log[m].t <= t) a = m;
      else b = m - 1;
    }
    return this.log[a]?.db ?? this.db;
  }
  /** The moments something was written, newest first, back to `from`. */
  *writes(from: number) {
    for (let i = this.log.length - 1; i > 0 && this.log[i].t >= from; i--) yield this.log[i].t;
  }

  subscribe = (f: () => void) => {
    this.heard.add(f);
    return () => void this.heard.delete(f);
  };
  get = () => this.db;
  private tell() {
    for (const f of this.heard) f();
  }
}

export const useDb = (keys: Keys) => useSyncExternalStore(keys.subscribe, keys.get, keys.get);

/** The time, `ms` apart while `on`. 0 until the browser has it. */
export function useNow(ms: number, on = true) {
  const [now, setNow] = useState(0);
  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms, on]);
  return now;
}

/** A sorted set's order, highest first: on a tie the later name is above, as `ZREVRANGE` has it. */
export const ranked = (scores: Scores) => (Object.keys(scores) as Player[]).sort((a, b) => scores[b] - scores[a] || (a < b ? 1 : -1));
export const rankOf = (scores: Scores, who: Player = "you") => ranked(scores).indexOf(who) + 1;

export const nth = (n: number) => n + (["th", "st", "nd", "rd"][n > 3 ? 0 : n] ?? "th");
export const many = (n: number, one: string, more = `${one}s`) => `${n} ${n === 1 ? one : more}`;
/** What's left of a key, as `4:59`. */
export function left(ms: number) {
  const s = Math.max(0, Math.ceil(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}
export const clock = (t: number) => new Date(t).toTimeString().slice(0, 8);
