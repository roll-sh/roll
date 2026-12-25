import type { SearchIndex } from "@/lib/search-api";

/** What holds documents under one name: an index, or a data stream with the indexes it has been written to, oldest first. */
export type Held = { name: string; stream: boolean; /** The engine's or roll's own, which begin with a dot. */ system: boolean; parts: SearchIndex[]; docs: number; bytes: number; health: string; /** Closed to searches. */ closed: boolean };

// Elasticsearch puts the day before the number, OpenSearch only the number.
const PART = /^\.ds-(.+?)(?:-\d{4}\.\d{2}\.\d{2})?-\d{6,}$/;
const WORST = ["green", "yellow", "red"];

/** Every index under the name people call it by. */
export function gathered(all: readonly SearchIndex[]): Held[] {
  const by = new Map<string, Held>();
  for (const i of [...all].sort((a, b) => a.index.localeCompare(b.index))) {
    const of = PART.exec(i.index)?.[1];
    const name = of ?? i.index;
    const key = `${!!of} ${name}`;
    const held = by.get(key) ?? { name, stream: !!of, system: name.startsWith("."), parts: [], docs: 0, bytes: 0, health: "green", closed: true };
    held.parts.push(i);
    held.docs += i.docs ?? 0;
    held.bytes += i.size_bytes ?? 0;
    if (WORST.indexOf(i.health) > WORST.indexOf(held.health)) held.health = i.health;
    held.closed &&= i.status === "close";
    by.set(key, held);
  }
  return [...by.values()];
}

/** The one index somebody made, where there's nothing to choose between. */
export function theOne(all: readonly SearchIndex[] | undefined) {
  const own = gathered(all ?? []).filter((h) => !h.system);
  return own.length === 1 ? own[0].name : undefined;
}

export type Order = "size" | "docs" | "name";
export const inOrder = (all: readonly Held[], by: Order) => [...all].sort((a, b) => (by === "size" ? b.bytes - a.bytes : by === "docs" ? b.docs - a.docs : 0) || a.name.localeCompare(b.name));
/** Those a part of a name is in. */
export const named = (all: readonly Held[], term: string) => {
  const has = term.trim().toLowerCase();
  return has ? all.filter((h) => h.name.toLowerCase().includes(has)) : all;
};

/** Indexes made by the day, the month or the number, under the beginning they share: "orders-" of "orders-2026.12.23". */
export type Family = Omit<Held, "name" | "stream" | "parts"> & { beginning: string; of: Held[] };
const DATED = /^(.+?[-_.])\d{4}(?:[-_.]?w?\d{1,2}){0,3}(?:[-_.]\d+)*$/;
/** With fewer than this, every one is in sight anyway. */
const MANY = 20;
export const isFamily = (x: Held | Family): x is Family => "of" in x;

/** Those that belong together as one, where there are many. Each stands by its size, or by all of them together. */
export function families(all: readonly Held[], by: Order): (Held | Family)[] {
  if (all.length <= MANY) return inOrder(all, by);
  const groups = new Map<string, Held[]>();
  for (const h of all) {
    const start = !h.stream && DATED.exec(h.name)?.[1];
    if (start) groups.set(start, [...(groups.get(start) ?? []), h]);
  }
  const together = [...groups].filter(([, of]) => of.length > 2);
  const inOne = new Set(together.flatMap(([, of]) => of));
  const made = together.map(
    ([beginning, of]): Family => ({
      beginning,
      of: inOrder(of, by),
      docs: of.reduce((n, h) => n + h.docs, 0),
      bytes: of.reduce((n, h) => n + h.bytes, 0),
      health: WORST[Math.max(...of.map((h) => WORST.indexOf(h.health)))] ?? "green",
      closed: of.every((h) => h.closed),
      system: of[0].system,
    }),
  );
  const name = (x: Held | Family) => (isFamily(x) ? x.beginning : x.name);
  return [...all.filter((h) => !inOne.has(h)), ...made].sort((a, b) => (by === "size" ? b.bytes - a.bytes : by === "docs" ? b.docs - a.docs : 0) || name(a).localeCompare(name(b)));
}
