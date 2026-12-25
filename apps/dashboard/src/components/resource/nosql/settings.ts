import type { NosqlSchema } from "@/lib/nosql-api";

/** What stands where a column's values were. A mask that doesn't fit a column's type shows a fixed value instead, so only those that fit are offered. */
const MASKS = [
  ["mask_default()", "A fixed value", /./],
  ["mask_null()", "Nothing", /./],
  ["mask_inner(1, 1)", "Its first and last letter", /^(ascii|text|varchar)$/],
] as const;
/** One that made a code from the value shows a fixed one: the code gave the value away to who guessed it. */
const plain = (call: string) => call.toLowerCase().replace(/\s|^system\./g, "").replace(/^default$|^mask_default$|^mask_hash(\(.*\))?$/, "mask_default()").replace(/^mask_null$/, "mask_null()");
/** The ways a column of this type can be hidden, with the one it has now, whatever that is. */
export function masksFor(type: string | undefined, now: string): { value: string; options: (readonly [string, string])[] } {
  const options = MASKS.filter(([, , fits]) => fits.test(type ?? "")).map(([call, says]) => [call, says] as const);
  const known = MASKS.find(([call]) => plain(call) === plain(now));
  if (known && options.some(([call]) => call === known[0])) return { value: known[0], options };
  return { value: now, options: [...options, [now, known?.[1] ?? now] as const] };
}

/** Every column that can be hidden: not a key, which finds the row. */
export const hideable = (schema: NosqlSchema) =>
  schema.keyspaces
    .filter((k) => !k.system)
    .flatMap((k) => k.tables.flatMap((t) => t.columns.filter((c) => !/^(partition_key|clustering)/.test(c.kind)).map((c) => ({ name: `${k.name}.${t.name}.${c.name}`, type: c.type }))));

/** As it's typed: `true`, a number, or words such as 5MiB. */
export function settingOf(typed: string): unknown {
  const v = typed.trim();
  if (/^(true|false)$/.test(v)) return v === "true";
  return /^\d{1,15}$/.test(v) ? Number(v) : v;
}
export const settingText = (v: unknown) => (v == null ? "" : typeof v === "object" ? JSON.stringify(v) : String(v));

/** Read when it starts, so it starts again with a new one (`RELOAD_SETTINGS` in nosql-engine's live.rs). */
export const restarts = (key: string) => /^(authenticator|shards|materialized_views_enabled|sasi_indexes_enabled|user_defined_functions_enabled|enable_(materialized_views|sasi_indexes|user_defined_functions)|smp|num_tokens)$/.test(key);
/** They decide who gets in. */
export const guards = (key: string) => /auth|role|credential|permission/.test(key);
