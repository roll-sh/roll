import { gathered } from "./indexes";

const parted = (indices: readonly string[]) => gathered(indices.map((index) => ({ index }) as Parameters<typeof gathered>[0][number])).filter((h) => !h.system);
/** What a daily copy holds, by the names people use: a data stream once, and nothing of the engine's own. */
export const copied = (indices: readonly string[]) => [...new Set(parted(indices).map((h) => h.name))];

/** The names in use. The indexes of a data stream brought back before have a number after the day, so the name before it is taken too. */
const inUse = (there: readonly string[]) => new Set([...there, ...copied(there)].flatMap((n) => [n, n.replace(/-\d{6,}$/, "")]));
/** "-dec-18", and "-dec-18-2" the second time. */
const dayEnd = (day: string, n: number) => `-${day.toLowerCase().replace(/[^a-z0-9]+/g, "-")}${n > 1 ? `-${n}` : ""}`;
/** What one comes back as: under its own name while that's free, else with the day of the copy after it. */
export function comesAs(name: string, there: readonly string[], day: string) {
  const taken = inUse(there);
  let as = name;
  for (let n = 1; taken.has(as); n++) as = name + dayEnd(day, n);
  return as;
}

/** Of those, the ones that are here too and so come back beside today's. */
export const besideOf = (indices: readonly string[], picked: readonly string[], there: readonly string[]) => {
  const taken = inUse(there);
  return parted(indices)
    .filter((h) => picked.includes(h.name) && taken.has(h.name))
    .map((h) => ({ name: h.name, stream: !!h.stream }));
};

/** A policy counts from when an index was first made, so an old one would be deleted again as soon as it's back. */
const NO_POLICY = ["index.lifecycle.name", "index.lifecycle.rollover_alias"];

const plain = (name: string) => name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
export type Bringing = { /** `_restore`'s body. */ body: Record<string, unknown>; /** The indexes that come of it, for `_recovery`. */ comes: string[]; /** What each is called then. */ as: Map<string, string> };

/**
 * How some of a copy's indexes are asked for. Those whose name is free come back under it. The others stand
 * beside what's there with the day of the copy after their name ("-dec-18"), never over it.
 *
 * The engine leaves a data stream out when it comes back under another name and only brings the indexes it's
 * made of, which are hidden: they're asked for by their own names, and stand there as indexes everybody sees.
 * What deletes them by themselves stays behind; OpenSearch's looks at names, so it's told to leave them alone.
 */
export function bringing(indices: readonly string[], picked: readonly string[], there: readonly string[], day: string, os = false): Bringing[] {
  const all = parted(indices).filter((h) => picked.includes(h.name));
  const taken = inUse(there);
  const [free, beside] = [all.filter((h) => !taken.has(h.name)), all.filter((h) => taken.has(h.name))];
  const own = (h: (typeof all)[number]) => (h.stream ? h.parts.map((p) => p.index) : [h.name]);
  const out: Bringing[] = [];
  if (free.length) out.push({ body: { indices: free.map((h) => h.name).join(",") }, comes: free.flatMap(own), as: new Map(free.map((h) => [h.name, h.name])) });
  if (beside.length) {
    let end = dayEnd(day, 1);
    for (let n = 2; beside.some((h) => taken.has(h.name + end)); n++) end = dayEnd(day, n);
    const [streams, others] = [beside.filter((h) => h.stream), beside.filter((h) => !h.stream)];
    const number = streams.some((h) => h.parts.length > 1) ? "$2" : "";
    const any = (l: typeof all) => l.map((h) => plain(h.name)).join("|");
    const stream = String.raw`\.ds-(${any(streams)})(?:-\d{4}\.\d{2}\.\d{2})?(-\d{6,})`;
    const [pattern, replacement] = !streams.length ? [`^(${any(others)})$`, `$1${end}`] : !others.length ? [`^${stream}$`, `$1${end}${number}`] : [`^(?:${stream}|(${any(others)}))$`, `$1$3${end}${number}`];
    const comes = beside.map((h) => own(h).map((i) => i.replace(new RegExp(pattern), replacement)));
    const settings = { ...(streams.length && { "index.hidden": false }), ...(os && { "index.plugins.index_state_management.auto_manage": false }) };
    out.push({
      // An alias on both would find everything twice.
      body: { indices: beside.flatMap(own).join(","), rename_pattern: pattern, rename_replacement: replacement, include_aliases: false, ignore_index_settings: NO_POLICY, ...(Object.keys(settings).length && { index_settings: settings }) },
      comes: comes.flat(),
      as: new Map(beside.map((h, i) => [h.name, comes[i]!.length > 1 ? h.name + end : comes[i]![0]!])),
    });
  }
  return out;
}
