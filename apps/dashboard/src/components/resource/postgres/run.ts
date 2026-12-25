import { unheard } from "@/lib/in-time";
import { api, ApiError, type QueryOutput } from "@/lib/roll-api";
import { onlyReads, READ_ONLY, READ_ONLY_RESULTS } from "./only-reads";

/** What Postgres said no with, apart from its code: `42P01: relation "x" does not exist`. */
export class Refused extends Error {
  constructor(
    message: string,
    readonly code: string,
  ) {
    super(message);
  }
}
/** It would have changed something, and ran as SQL that only reads. */
export const wouldWrite = (e: unknown) => e instanceof Refused && e.code === "25006";

function refused(e: unknown): Error {
  const said = e instanceof Error ? e.message : String(e);
  const [, code, message] = /^([0-9A-Z]{5}): ([\s\S]+)$/.exec(said) ?? [];
  if (!code) return e instanceof Error ? e : new Error(said);
  return new Refused(message.charAt(0).toUpperCase() + message.slice(1), code);
}

type How = {
  /** Postgres refuses it any change. */
  reads?: boolean;
  /** Rows kept of the answer. */
  rows?: number;
  /** It's stopped after this long. What somebody runs has as long as it takes, and a button that stops it. */
  seconds?: number;
  /** What `stop` finds it by. */
  mark?: string;
};
/** Runs SQL on a compute, which wakes when it sleeps. What only reads runs in a read-only transaction. */
export async function run(endpoint: string, sql: string, { reads, rows = 10_000, seconds = 86_400, mark }: How = {}): Promise<QueryOutput> {
  try {
    const out = await api.query(endpoint, (mark ? noted(mark) : "") + (reads ? READ_ONLY : "") + sql, { bound: { rows, bytes: 16 << 20, ms: seconds * 1000 } });
    return reads ? { ...out, results: out.results.slice(READ_ONLY_RESULTS) } : out;
  } catch (e) {
    throw refused(unheard(e, !!reads));
  }
}
/** What a `select count(*)` says, or null: a question can wait two seconds for it, and no longer. */
export async function counted(endpoint: string, sql: string): Promise<number | null> {
  // Its condition is somebody's own words: what would do more than read isn't run to count.
  if (!onlyReads(sql)) return null;
  const count = run(endpoint, sql, { reads: true, rows: 10, seconds: 2 }).then(
    (out) => Number(out.results.at(-1)?.rows[0]?.[0] ?? NaN),
    () => NaN,
  );
  const n = await Promise.race([count, new Promise<number>((late) => setTimeout(late, 2000, NaN))]);
  return Number.isNaN(n) ? null : n;
}
const noted = (mark: string) => `/* roll:${mark} */ `;
/** Stops what runs with this mark. Postgres lets a role stop what's its own, so it's asked as whoever ran it. */
export const stop = (endpoint: string, mark: string) =>
  api.query(endpoint, `select pg_catalog.pg_cancel_backend(pid) from pg_catalog.pg_stat_activity where pid <> pg_catalog.pg_backend_pid() and query like '${noted(mark)}%'`, { bound: { rows: 10, bytes: 1000, ms: 10_000 } });
export const wasStopped = (e: unknown) => e instanceof Refused && e.code === "57014";

/** Its compute sleeps. What a page asks by itself doesn't wake it. */
export const sleeping = (e: unknown) => e instanceof ApiError && e.status === 409 && e.code === "asleep";
/** A compute's tables for somebody who pressed something for them, which wakes it. */
export async function tablesFor(endpoint: string) {
  try {
    return await api.schema(endpoint);
  } catch (e) {
    if (!sleeping(e)) throw e;
  }
  await api.start(endpoint);
  return api.schema(endpoint);
}
/**
 * The rows of one statement of the page's own. For the operator as a role that can only read, never as
 * the superuser, who would run whatever a view has in it. That role isn't open to a project's people yet
 * (MEMBERS_READ_ONLY_SQL), whose SQL is the branch's own role's.
 */
export async function look(endpoint: string, sql: string, person: boolean, seconds = 20) {
  if (person) return (await run(endpoint, sql, { reads: true, rows: 2000, seconds })).results.at(-1)?.rows ?? [];
  try {
    return (await api.query(endpoint, sql, { read_only: true, bound: { rows: 2000, bytes: 16 << 20, ms: seconds * 1000 } })).results.at(-1)?.rows ?? [];
  } catch (e) {
    throw refused(unheard(e, true));
  }
}
