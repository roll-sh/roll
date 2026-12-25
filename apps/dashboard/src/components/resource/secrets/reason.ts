import type { Came } from "./came";
import { upper } from "./words";

type From = { kind: string; ref: string; field?: string };
/** What a reason is about: who the ids in it are here, and what the value comes from ("the billing database"). */
export type About = { who?: (id: string) => string; what?: string };
/** `more`: the server says something exact as well, as the step that failed, that isn't in the sentence. */
export type Plain = { says: string; more?: true; /** Trying again doesn't help, a new link does. */ link?: true };

const nouns: Record<string, string> = { postgres: "database", redis: "database", nosql: "database", outside_database: "database", bucket: "bucket", stream: "stream", queue: "queue", search: "search cluster", service: "service", directory: "directory", pki: "certificate authority" };
/** "the billing database": something by the name it has here, in a sentence. Never its id. */
export function thing(l: From, came: Pick<Came, "name">): string {
  const noun = nouns[l.kind];
  const name = came.name(l);
  if (name === l.ref && l.kind !== "bucket") return noun ? `the ${noun} it comes from` : "what it comes from";
  return noun && !name.toLowerCase().includes(noun) ? `the ${name} ${noun}` : noun ? `the ${name}` : name;
}

/** What starts a sentence gets a capital, but a name stays as it's written: "iris", "openai". */
const start = (what: string) => (/^(the|what|you|somebody|an?|another)( |$)/.test(what) ? upper(what) : what);

/**
 * Why something didn't work, as one sentence for a person. The server's own words (sweep.rs, read.rs,
 * saas.rs, backup_schedule.rs, notifications.rs, sinks.rs) are for its log: they name people and things by their ids.
 * What isn't known here is `undefined`, and stays under `<Raw>`.
 */
export function plainly(raw: string, { who, what = "what it comes from" }: About = {}): Plain | undefined {
  return sentence(raw, who, what);
}

function sentence(why: string, who: About["who"], what: string): Plain | undefined {
  /** "iris linked it, but can't …", or "Whoever linked it can't …". */
  const but = (id: string, did: string, not: string) => {
    const name = who?.(id);
    return !name ? `Whoever ${did} can't ${not}` : name === "somebody who left" ? `Whoever ${did} has left` : `${start(name)} ${did}, but can't ${not}`;
  };
  let m = /(\S+) (?:linked (?:it|\S+ to .+?)|wrote this link) and may no longer /.exec(why);
  if (m) return { says: `${but(m[1], "linked it", `use ${what} any more`)}. Anyone who can use it may unlink it here, then link it anew.`, link: true };
  if (/ isn't in this project(?: any more\b|$)| isn't on this project's canvas any more$/.test(why)) return { says: `${start(what)} isn't in this project any more.` };
  if (/ doesn't exist any more$/.test(why)) return { says: `${start(what)} isn't there any more.` };
  m = / was registered by (\S+?), who may no longer manage /.exec(why);
  if (m) return { says: `${but(m[1], "added it", "manage this project any more")}. An admin can add it again.` };
  m = /^(\S+) set this (schedule|sink) up and may no longer /.exec(why);
  if (m) return { says: `${but(m[1], "set it up", m[2] === "sink" ? "manage this project any more" : "read everything here any more")}. An admin can set it up again.` };
  m = /^(\S+) (can no longer sign in|is no longer a member|may no longer read|may no longer use)/.exec(why);
  if (m) return { says: `${who ? start(who(m[1])) : "Whoever it was for"} ${{ "can no longer sign in": "can't sign in any more", "is no longer a member": "left the project", "may no longer read": "can't read these any more", "may no longer use": "can't use that workspace any more" }[m[2]]}.` };
  if (/may or may not have changed/.test(why)) return { says: `${start(what)} didn't answer in time, so what's in it may have changed already. Rotate it again to be sure.`, more: true };
  // Only its own answer: one from what it asked on the way isn't its.
  const status = Number(/^[^:]*\banswered ([45]\d\d)\b/.exec(why)?.[1]);
  const it = start(what);
  if (status === 401) return { says: `${it} refused roll's sign-in.`, more: true };
  if (status === 403) return { says: `${it} doesn't let roll do that.`, more: true };
  if (status === 429) return { says: `${it} asked roll to wait.`, more: true };
  if (status >= 500) return { says: `${it} had a problem of its own.`, more: true };
  if (/timed? ?out|unreachable|didn't answer|connection refused/i.test(why)) return { says: `${it} didn't answer.`, more: true };
  return undefined;
}

/** What the check of Activity found, by the kind it gives (audit.rs). */
export const brokenSays = (b: { reason: string }) =>
  ({
    head: "Lines at the end were changed or taken out.",
    truncated: "Lines at the end are missing.",
    rewritten: "Lines aren't as roll wrote them.",
    unchained: "There are lines in it that roll didn't write.",
    stale: "roll hasn't signed the newest lines for hours, so it can't vouch for them.",
  })[b.reason] ?? "Lines aren't as roll wrote them.";
