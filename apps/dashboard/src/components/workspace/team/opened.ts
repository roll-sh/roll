import { ApiError, callQuiet } from "@/lib/roll-api";
import { qs, type AuditEntry, type Overview } from "@/lib/secrets-api";
import { manages } from "@/lib/workspace-members";
import { searchOf } from "../../resource/address";
import { opensPage } from "../../resource/page";
import { kinds } from "../../resource/secrets/acts";
import type { Whose } from "./keys";
import type { Way } from "./people";
import { list, whose as its } from "./words";

/** How far back what somebody opened is counted, in days. */
export const BACK = 90;
/** The most rows read: for one person, and for several, whose rows are told apart here. */
const ROWS = [1_000, 10_000] as const;
const BACKUP = "project.backup";
/** What somebody knows of a project's secrets. */
export type Opened = {
  /** They could open values. */
  could: boolean;
  /**
   * How many secrets they opened. At least so many, unless it's `whole`: what somebody read with a
   * token of theirs (`roll run`, a script) is written down under the token.
   */
  opened: number;
  /** Counted with their tokens. */
  whole?: boolean;
  /** They took a backup, which has every value in it. */
  backup: boolean;
  /** Whoever opened them. */
  by: string[];
};

/** An admin opens every value, a developer where it isn't protected or where they were let in by name, a viewer none. */
const opens = ({ role, environments }: Pick<Way, "role" | "environments">, env: Overview["environments"][number]) => (role === "developer" || manages(role)) && (environments?.length ? environments.includes(env.slug) : manages(role) || !env.protected);

/** What of it is said, whoever counted. */
export type Knew = Pick<Opened, "could" | "opened" | "whole" | "backup">;

/** Up to how many keys one row names. */
const NAMES = 200;
/** What one person did there, with every token of theirs where rolld says whose a token is. */
async function rowsOf(at: string, user: string, asked: Record<string, string | number | boolean>) {
  try {
    const rows = await callQuiet<(AuditEntry & { person?: string })[]>(`${at}/audit${qs({ person: user, ...asked })}`);
    // A rolld from before `person` answers everybody's.
    if (rows.every((r) => r.person === user)) return { rows, whole: rows.length < ROWS[0] && rows.every((r) => r.keys.length < NAMES) };
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 403)) throw e;
  }
  return { rows: await callQuiet<AuditEntry[]>(`${at}/audit${qs({ actor: user, ...asked })}`), whole: false };
}

/** What they could open and what they did. Nothing where there are no secrets, or where whoever asks may not look. */
export async function openedBy(project: string, whose: readonly Whose[], now = Date.now()): Promise<Opened | undefined> {
  const at = `/v1/secrets/projects/${encodeURIComponent(project)}`;
  try {
    const { environments } = await callQuiet<Overview>(at);
    const full = environments.filter((e) => e.secrets > 0);
    if (!full.length) return undefined;
    const users = whose.map((w) => w.user);
    const one = users.length === 1;
    const asked = { action: kinds.seen[1], since: now - BACK * 864e5, limit: ROWS[one ? 0 : 1], digests: false };
    const { rows, whole } = one ? await rowsOf(at, users[0], asked) : { rows: await callQuiet<AuditEntry[]>(`${at}/audit${qs(asked)}`), whole: false };
    const theirs = one ? rows : rows.filter((r) => users.includes(r.actor));
    // A backup's line names what else it holds, not secrets.
    const which = theirs.filter((r) => r.action !== BACKUP).flatMap((r) => r.keys.map((k) => `${r.path ?? ""} ${k}`));
    const could = whose.some((w) => w.ways.some((way) => full.some((e) => opens(way, e))));
    if (!could && !theirs.length) return undefined;
    return { could, opened: new Set(which).size, whole, backup: theirs.some((r) => r.action === BACKUP), by: one ? users.filter(() => theirs.length) : [...new Set(theirs.map((r) => r.actor))] };
  } catch (e) {
    if (e instanceof ApiError && [403, 404, 405].includes(e.status)) return undefined;
    throw e;
  }
}

/** "opened at least 4 in the last 90 days", or nothing where nothing says they did. `of`: of what, where that isn't said already. */
const openedSaid = ({ opened, whole, backup }: Pick<Opened, "opened" | "whole" | "backup">, of?: string) =>
  backup ? `took a backup of all ${of ?? "of them"} in the last ${BACK} days` : opened ? `opened ${whole ? "" : "at least "}${opened}${of ? ` of ${of}` : ""} in the last ${BACK} days` : "";
/** "iris could read this project's secrets, and opened at least 4 in the last 90 days." `also`: after what else they may know. */
export function knewSecrets(who: string, secrets: Knew, also = false, all = "this project's secrets") {
  const too = also ? "also " : "";
  if (!secrets.could) return `${who} ${too}${openedSaid(secrets, all)}.`;
  const did = openedSaid(secrets);
  return `${who} could ${too}read ${all}${did && `, and ${did}`}.`;
}

/** The same as one thing among others: "this project's secrets, at least 4 opened in the last 90 days". */
export const secretsKnown = ({ backup, opened, whole }: Knew) =>
  `this project's secrets${backup ? `, all in a backup they took` : opened ? `, ${whole ? "" : "at least "}${opened} opened in the last ${BACK} days` : ""}`;
/** The same of several projects: whose secrets they could read, then how many they opened where. */
export function knewIn(who: string, of: readonly { name: string; secrets: Knew }[], also = false) {
  if (of.length === 1) return knewSecrets(who, of[0].secrets, also, `${its(of[0].name)} secrets`);
  // Where they opened something comes first, so that a long list doesn't leave it out.
  const rank = ({ secrets }: (typeof of)[number]) => (secrets.backup ? Infinity : secrets.opened);
  const all = [...of].sort((a, b) => (rank(a) === rank(b) ? 0 : rank(b) - rank(a)));
  const backups = all.filter((p) => p.secrets.backup);
  const some = all.filter((p) => !p.secrets.backup && p.secrets.opened);
  const did = [
    some.length && `opened ${list(some.map(({ name, secrets }) => `${secrets.whole ? "" : "at least "}${secrets.opened} in ${name}`))}`,
    backups.length && `took a backup of all in ${list(backups.map((p) => p.name))}`,
  ].filter(Boolean);
  return `${who} could ${also ? "also " : ""}read the secrets of ${list(all.map((p) => p.name))}.${did.length ? ` In the last ${BACK} days ${who === "You" ? "you" : "they"} ${did.join(", and ")}.` : ""}`;
}

/** Where it says who opened what: only their lines, where one person opened something. */
export const openedAt = (project: string, { by }: Pick<Opened, "by">) =>
  `/dashboard/projects/${encodeURIComponent(project)}${opensPage("secrets") ? searchOf({ card: "secrets", place: "activity", show: "seen", who: by.length === 1 ? by[0] : undefined }) : "/secrets?view=audit"}`;
