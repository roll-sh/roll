import { ANALYTICS_SETTING } from "@/lib/search-analytics";
import { mappingNotes, mappingRows, type MappedField } from "@/lib/search-docs";

type Answer = Record<string, { aliases?: Record<string, unknown>; settings?: { index?: Record<string, unknown> } } | undefined>;

/** What an index is made of, of what `GET /<index>` answers. A data stream answers with every index it has been written to, and the last one is what's written to now. */
export function madeOf(text: string) {
  const said = JSON.parse(text) as Answer;
  const names = Object.keys(said).sort();
  const last = said[names[names.length - 1]] ?? {};
  const index = last.settings?.index ?? {};
  /** A setting by its path, however the answer nests it. */
  const get = (path: string): string | undefined => {
    let at: unknown = index;
    for (const part of path.split(".")) at = (at as Record<string, unknown> | undefined)?.[part];
    const v = at ?? index[path];
    return v === undefined || v === null || typeof v === "object" ? undefined : String(v);
  };
  const rows = mappingRows(said);
  const created = Number(get("creation_date"));
  return {
    names,
    rows,
    fields: rows.map((r): MappedField => ({ name: r.name, type: r.type })),
    notes: mappingNotes(said),
    aliases: Object.keys(last.aliases ?? {}),
    created: Number.isFinite(created) && created > 0 ? created / 1000 : undefined,
    /** In Elasticsearch's own words, as "1s". */
    refresh: get("refresh_interval"),
    copies: Number(get("number_of_replicas") ?? 0),
    uuid: get("uuid"),
    policy: get("lifecycle.name"),
    /** What people search for in it is kept. */
    keeps: get(ANALYTICS_SETTING.replace(/^index\./, "")) === "true",
  };
}
export type Made = ReturnType<typeof madeOf>;
