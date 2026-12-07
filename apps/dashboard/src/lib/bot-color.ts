/**
 * A bot's colour (docs/code/bots.md §10.1): the fill of its head, a faint tint where its row or its
 * panel is, never text or a button. The server keeps the name a person picked (`avatar.color`);
 * a bot with none gets one here, the same everywhere the dashboard draws it. Bots the viewer works
 * with take theirs in the order they were made, each the first one its neighbours don't have
 * (`assignColors`, from the team's store), so a list never shows two alike by chance; anyone
 * else's comes from its seed.
 */

import { useSyncExternalStore } from "react";
import { BOT_COLORS, type Avatar, type BotColor } from "./bots-api";
import { faceKey } from "./bot-face";
import { random } from "./portrait";

export { BOT_COLORS, type BotColor };

/** The colour's tokens (globals.css): the head's fill and the ink of its face. */
export const colorVars = (c: BotColor) => ({ fill: `var(--bot-${c})`, ink: `var(--bot-${c}-ink)` });

/** The colour a seed draws. */
export function seedColor(seed: string): BotColor {
  return BOT_COLORS[Math.floor(random(`color:${seed.toLowerCase()}`)() * BOT_COLORS.length)];
}

const key = (owner: string, handle: string) => `${owner.toLowerCase()}/${handle.toLowerCase()}`;

let assigned = new Map<string, BotColor>();
let version = 0;
const listeners = new Set<() => void>();

interface Colored {
  owner: string;
  handle: string;
  avatar: Avatar | null;
  created_at: number;
  id: string;
}

/**
 * Colours for the bots the viewer works with that have none of their own: in the order they were
 * made, each takes the first colour from its seed's that no bot before it took (a picked colour
 * counts), starting over once all ten are taken.
 */
export function colorsFor(bots: readonly Colored[]): Map<string, BotColor> {
  const out = new Map<string, BotColor>();
  const used = new Set<BotColor>();
  for (const b of bots) if (b.avatar?.kind === "generated" && b.avatar.color) used.add(b.avatar.color);
  const order = [...bots].sort((a, c) => a.created_at - c.created_at || a.id.localeCompare(c.id));
  for (const b of order) {
    if (b.avatar?.kind === "generated" && b.avatar.color) continue;
    if (used.size >= BOT_COLORS.length) used.clear();
    const start = BOT_COLORS.indexOf(seedColor(seedOf(b.owner, b.handle, b.avatar)));
    let c = BOT_COLORS[start];
    for (let i = 0; i < BOT_COLORS.length; i++) {
      c = BOT_COLORS[(start + i) % BOT_COLORS.length];
      if (!used.has(c)) break;
    }
    used.add(c);
    out.set(key(b.owner, b.handle), c);
  }
  return out;
}

/** The team's store tells it which bots the viewer works with. */
export function assignColors(bots: readonly Colored[]) {
  const next = colorsFor(bots);
  if (next.size === assigned.size && [...next].every(([k, v]) => assigned.get(k) === v)) return;
  assigned = next;
  version++;
  listeners.forEach((l) => l());
}

/** A face's seed as `BotAvatar` reads it. */
export const seedOf = (owner: string, handle: string, avatar?: Avatar | null) => (avatar?.kind === "generated" && avatar.seed ? `bot:${avatar.seed}` : `bot:${key(owner, handle)}`);

/** A bot's colour: the one picked, else the one it was given here, else its seed's. */
export function botColor(owner: string, handle: string, avatar?: Avatar | null): BotColor {
  if (avatar?.kind === "generated" && avatar.color) return avatar.color;
  return assigned.get(key(owner, handle)) ?? seedColor(seedOf(owner, handle, avatar));
}

/** `botColor`, kept up to date as the team's colours are given out. */
export function useBotColor(owner: string, handle: string, avatar?: Avatar | null): BotColor {
  useSyncExternalStore(
    (l) => (listeners.add(l), () => void listeners.delete(l)),
    () => version,
    () => 0,
  );
  return botColor(owner, handle, avatar);
}

/** A colour no bot in `taken` has, starting from `seed`'s (a new bot's default). */
export function freeColor(taken: readonly BotColor[], seed: string): BotColor {
  const start = BOT_COLORS.indexOf(seedColor(seed));
  for (let i = 0; i < BOT_COLORS.length; i++) {
    const c = BOT_COLORS[(start + i) % BOT_COLORS.length];
    if (!taken.includes(c)) return c;
  }
  return BOT_COLORS[start];
}

/**
 * `n` faces' seeds for a picker: letters and digits, as the server takes them. No two look alike
 * (`faceKey`), and none looks like one of `taken` (the owner's bots' `seedOf`) while there are
 * others to offer.
 */
export function faceSeeds(n = 8, taken: readonly string[] = []): string[] {
  const seen = new Set(taken.map(faceKey));
  const out: string[] = [];
  for (let tries = 0; out.length < n; tries++) {
    const seed = Math.random().toString(36).slice(2, 10);
    // The face is drawn from `seedOf`'s name for the seed.
    const key = faceKey(`bot:${seed}`);
    if (seen.has(key) && tries < 400) continue;
    seen.add(key);
    out.push(seed);
  }
  return out;
}
