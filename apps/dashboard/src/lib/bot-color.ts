/**
 * A bot's colour (docs/code/bots.md §10.1): the fill of its head, a faint tint where its row or its
 * panel is, never text or a button. The server keeps the name a person picked (`avatar.color`);
 * a bot with none gets one here, the same everywhere the dashboard draws it. Bots the viewer works
 * with take theirs in the order they were made, each the first one its neighbours don't have
 * (`assignLooks`, from the team's store), so a list never shows two alike by chance; anyone
 * else's comes from its seed.
 */

import { useSyncExternalStore } from "react";
import { BOT_COLORS, type Avatar, type BotColor } from "./bots-api";
import { BUILDS, faceKey, faceTraits, isShape, type BuildKind } from "./bot-face";
import { random } from "./portrait";

export { BOT_COLORS, type BotColor };

/** The colour's tokens (globals.css): the head's fill and the ink of its face. */
export const colorVars = (c: BotColor) => ({ fill: `var(--bot-${c})`, ink: `var(--bot-${c}-ink)` });

/** The colour a seed draws. */
export function seedColor(seed: string): BotColor {
  return BOT_COLORS[Math.floor(random(`color:${seed.toLowerCase()}`)() * BOT_COLORS.length)];
}

const key = (owner: string, handle: string) => `${owner.toLowerCase()}/${handle.toLowerCase()}`;

interface BotLook {
  seed: string;
  color: BotColor;
  image: string | null;
}

let assigned = new Map<string, BotLook>();
const listeners = new Set<() => void>();
const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => void listeners.delete(l);
};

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

/** A face's seed as `BotAvatar` reads it. */
export const seedOf = (owner: string, handle: string, avatar?: Avatar | null) => (avatar?.kind === "generated" && avatar.seed ? `bot:${avatar.seed}` : `bot:${key(owner, handle)}`);

function lookOf(owner: string, handle: string, avatar?: Avatar | null, color?: BotColor): BotLook {
  const seed = seedOf(owner, handle, avatar);
  const picked = avatar?.kind === "generated" ? avatar.color : null;
  return { seed, color: picked ?? color ?? seedColor(seed), image: avatar?.kind === "image" ? avatar.url : null };
}

/** A review or comment can name a teammate by handle alone. Keep its saved face with its colour. */
export function assignLooks(bots: readonly Colored[]) {
  const colors = colorsFor(bots);
  const next = new Map<string, BotLook>();
  for (const b of bots) {
    const name = key(b.owner, b.handle);
    const look = lookOf(b.owner, b.handle, b.avatar, colors.get(name));
    const was = assigned.get(name);
    next.set(name, was && was.seed === look.seed && was.color === look.color && was.image === look.image ? was : look);
  }
  if (next.size === assigned.size && [...next].every(([k, v]) => assigned.get(k) === v)) return;
  assigned = next;
  listeners.forEach((l) => l());
}

export function botColor(owner: string, handle: string, avatar?: Avatar | null): BotColor {
  if (avatar?.kind === "generated" && avatar.color) return avatar.color;
  return assigned.get(key(owner, handle))?.color ?? seedColor(seedOf(owner, handle, avatar));
}

/** Explicit pictures (including picker previews) always win. Subscribe to this bot alone. */
export function useBotLook(owner: string, handle: string, avatar?: Avatar | null): BotLook {
  const name = key(owner, handle);
  const known = useSyncExternalStore(subscribe, () => assigned.get(name), () => undefined);
  return !avatar && known ? known : lookOf(owner, handle, avatar, known?.color);
}

export function useBotColor(owner: string, handle: string, avatar?: Avatar | null): BotColor {
  return useBotLook(owner, handle, avatar).color;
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
 * One seed per build. Mix two silhouettes for each classic, preferring builds the picker
 * hasn't shown yet, then ones the team hasn't taken. The profile supplies its own first face.
 */
export function faceSeeds(taken: readonly string[], selected?: string, recent: readonly string[] = []): string[] {
  const team = taken.map(faceTraits);
  const shown = recent.map(faceTraits);
  const seen = new Set([...team, ...shown].map(faceKey));
  const visited = new Set(shown.map((f) => f.build));
  const familiar = new Set(team.map((f) => f.build));
  const current = selected ? faceTraits(selected) : null;
  const eyes = new Set(current ? [current.eyeKind] : []);
  const remaining = BUILDS.filter((b) => b !== current?.build);
  const prefer = (list: BuildKind[], test: (b: BuildKind) => boolean) => {
    const matches = list.filter(test);
    return matches.length ? matches : list;
  };
  const out: string[] = [];
  let suffix = Math.floor(Math.random() * 36 ** 8);
  while (remaining.length) {
    const unseen = prefer(remaining, (b) => !visited.has(b));
    const fresh = prefer(unseen, (b) => !familiar.has(b));
    const mixed = prefer(fresh, (b) => isShape(b) === (out.length % 3 !== 2));
    const build = mixed[Math.floor(Math.random() * mixed.length)];
    remaining.splice(remaining.indexOf(build), 1);

    // Vary the expression without changing the silhouette. Even if every expression is
    // taken, that build must still be available in the full picker.
    const sample = () => {
      const seed = `shape_${build}_${(suffix++).toString(36)}`;
      return { seed, face: faceTraits(`bot:${seed}`) };
    };
    let choice = sample();
    for (let i = 0; i < 24; i++) {
      if (!seen.has(faceKey(choice.face)) && !eyes.has(choice.face.eyeKind)) break;
      const next = sample();
      if (!seen.has(faceKey(next.face))) choice = next;
    }
    eyes.add(choice.face.eyeKind);
    out.push(choice.seed);
  }
  return out;
}
