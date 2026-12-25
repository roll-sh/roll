import { ApiError, callQuiet } from "@/lib/roll-api";
import type { ResourceKind } from "@/lib/workspace-api";
import { endOf, type MadeKey } from "../workspace/team/keys";
import type { Knew } from "../workspace/team/opened";
import { askPath, type Ask } from "../workspace/team/role";
import { list } from "../workspace/team/words";

type Card = { kind: ResourceKind; ref: string; name: string };
/** A key somebody made. `opens` is what it opens, and says which of the products' own routes ends it. */
export type LeftKey = { opens: string; ref: string; /** The card's name. */ card: string; id: string; /** Which one, where its id is only a place (`hook_id`). */ which?: string | null; name: string; /** Left out where nobody counts, `null` where it was never used. */ used_at?: number | null };
/** A role somebody else has for a while because they said yes. It goes on without them. `handle`: who has it, `others`: who else said yes. */
export type LeftYes = Pick<Ask, "id" | "handle" | "role" | "thing" | "environment" | "until"> & { others: string[] };
/** One project somebody would lose, where something of theirs is left. */
export type LeftIn = {
  id: string;
  name: string;
  /** Whether the one who asks may end keys there. */
  can_end: boolean;
  keys: LeftKey[];
  /** Only for who may end them. */
  yeses?: LeftYes[];
  /** What has one password for everybody, and they could see it. */
  knows: Card[];
  /** They could read its secrets, or did. Left out where they couldn't, where it has none, and by a rolld that can't say. */
  secrets?: Knew;
  /** Keys that don't say who made them. */
  unnamed: number;
  /** What didn't answer, by name. */
  unheard: string[];
};
/** What taking somebody out of an organisation ends, and what it leaves (GET /v1/orgs/{org}/members/{user}/leaving). */
export type Leaving = {
  ends: { projects: number; repositories: number; tokens: number; shares: number; leases: number };
  /** Projects of the organisation they're in another way too. */
  stays: { id: string; name: string }[];
  projects: LeftIn[];
  /** Keys that open several buckets: none of them says who made it. */
  several: number;
  /** In how many projects whoever asks may not see who opened secrets. */
  unchecked?: number;
};

/** `null`: this rolld can't say yet, so the question is only what it always was. */
export const readLeaving = (org: string, user: string) =>
  callQuiet<Leaving>(`/v1/orgs/${encodeURIComponent(org)}/members/${encodeURIComponent(user)}/leaving`).catch((e: unknown) => {
    if (e instanceof ApiError && [404, 405].includes(e.status)) return null;
    throw e;
  });

/** What ends a key, or nothing for a kind this page doesn't know. */
export function toEnd(k: LeftKey): MadeKey | undefined {
  const path = Object.hasOwn(endOf, k.opens) ? endOf[k.opens as keyof typeof endOf](k.ref, k.id, k.which) : undefined;
  return path === undefined ? undefined : { id: path, card: k.card, name: k.name, end: path };
}

/** What ends a role they said yes to, told apart from a key by its words. */
export const toEndRole = (project: string, y: LeftYes): MadeKey => ({ id: askPath(y.id), card: project, name: `${y.handle}'s role`, end: askPath(y.id) });

const count = (n: number, one: string, more = `${one}s`) => (n ? [`${n === 1 ? "1" : n} ${n === 1 ? one : more}`] : []);
/** What goes with them, in a sentence or two. */
export function saysEnds({ ends, stays }: Leaving, me: boolean) {
  const lose = [...count(ends.projects, "project"), ...count(ends.repositories, "repository", "repositories")];
  const stop = [...count(ends.tokens, "token"), ...count(ends.shares, "shared secret"), ...count(ends.leases, "temporary password")];
  const n = ends.tokens + ends.shares + ends.leases;
  return [
    lose.length ? `${me ? "You" : "They"} lose ${list(lose)}.` : `No project or repository is lost.`,
    stop.length ? `${list(stop)} of ${me ? "yours" : "theirs"} ${n === 1 ? "stops" : "stop"} working.` : "",
    stays.length ? `${me ? "You" : "They"} stay in ${list(stays.map((p) => p.name))}: ${me ? "you" : "they"} were added there too.` : "",
  ]
    .filter(Boolean)
    .join(" ");
}
