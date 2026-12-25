import { decoyUse } from "@/lib/secrets-decoy";
import { ISSUE_TITLE } from "@/lib/secrets-issues";
import type { Finding, Item } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import type { FoundElse } from "./found";
import { plainly, type About } from "./reason";

export const listed = (names: readonly string[]) => (names.length < 2 ? names.join("") : names.slice(0, -1).join(", ") + " and " + names.at(-1));
/** Any one of them is enough. */
export const either = (names: readonly string[]) => (names.length < 2 ? names.join("") : names.length < 4 ? names.slice(0, -1).join(", ") + " or " + names.at(-1) : `${names.slice(0, 2).join(", ")} or ${names.length - 2} others`);
/** Environments in a sentence. All of a dozen aren't named one by one. */
export const places = (some: readonly { name: string }[], all: number) => (some.length > 3 && some.length === all ? `all ${all} environments` : listed(some.map((e) => e.name)));
/** Where something is used, and there are folders that weren't read. */
export const notAll = "Not every folder was read";
export const upper = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
/** What a request does to one secret. That a value is another one is said from its fingerprints only. */
export const didTo = (i: Pick<Item, "what" | "from_fp" | "to_fp">) =>
  upper(i.what.map((w) => (hasMoved(w) ? fromWhere(w) : w === "relinked" ? "linked again" : w !== "changed" ? w : !i.from_fp || !i.to_fp ? "can't tell if it changed" : i.from_fp === i.to_fp ? "same value" : w)).join(", "));
/** A move is said with the folder it came from, `moved from /payments`. */
export const hasMoved = (what: string) => what.startsWith("moved from ");
export const fromWhere = (what: string) => (what === "moved from /" ? "moved from the top" : what.replace("from /", "from "));
export const first = (who: string) => (who === "you" ? "You" : who);
export const many = (n: number, one: string, more = one + "s") => `${n} ${n === 1 ? one : more}`;

/** When something changed or ends, short enough for a column: "3h ago", else its day. */
export function when(ms: number, now = Date.now()) {
  if (ms <= now && now - ms < 86_400_000) return agoMs(ms, now);
  const d = new Date(ms);
  return d.toLocaleDateString("en-US", { month: "short", day: "numeric", // "Jan 1" is the next one; only what's further off needs its year.
    ...(Math.abs(ms - now) > 300 * 86_400_000 && { year: "numeric" }),
   });
}

/** Asked wherever its hosts are taken away: what's read then can't be taken back. */
export const givesAway = (key: string) => `Let sandboxes and previews have ${key} itself? Those that may read it get the value from now on, and what they read can't be taken back. What has its stand-in now stops working.`;

/** The same finding in several environments is one thing to fix. */
export type Trouble = { key: string; path: string; issue: Finding["issue"]; envs: string[]; first: Finding; all: Finding[]; /** One about a sync: where it goes, and what's wrong. */ sync?: { name: string; says: string }; /** One about a source, whose name is its key. */ source?: string; /** One about a key or certificate: what opens it, and what's wrong. */ cert?: { item: string; says: string }; /** One about anything else that isn't a secret. */ other?: FoundElse };
/** What can't wait comes first: somebody else may be using it now. */
const order: Finding["issue"][] = ["leaked", "resource_leaked", "decoy_used", "exposed", "public", "missing", "expired", "production_unprotected"];
const rank = (i: Finding["issue"]) => (order.includes(i) ? order.indexOf(i) : order.length);
export function troubles(found: readonly Finding[]): Trouble[] {
  const out: Trouble[] = [];
  for (const f of found) {
    const same = out.find((t) => t.issue === f.issue && t.key === f.key && t.path === f.path && !f.leak && !f.decoy);
    if (same) {
      same.envs.push(f.environment);
      same.all.push(f);
    } else out.push({ key: f.key, path: f.path, issue: f.issue, envs: [f.environment], first: f, all: [f] });
  }
  return out.sort((a, b) => rank(a.issue) - rank(b.issue));
}

/** "7 secrets to fix". A sync, a source or a key isn't a secret: with one of those among them, they're things. */
export const toFixSaid = (bad: readonly Trouble[]) => `${bad.length} ${bad.some((t) => t.sync || t.source || t.cert || t.other) ? "thing" : "secret"}${bad.length === 1 ? "" : "s"} to fix`;

/** What a finding says under the name it's about. */
export function saying(t: Trouble, nameOf: (env: string) => string, aboutIt?: (f: Finding) => About): string {
  const { first } = t;
  const names = t.envs.filter(Boolean).map(nameOf);
  const where = names.length > 4 ? `${names.at(-1)} and ${names.length - 1} others` : listed(names);
  const inside = where && " in " + where;
  switch (t.issue) {
    case "leaked":
      // Of text somebody handed in, the server names who by their id.
      return / reported published$/.test(first.leak?.found ?? "") ? "Leaked: somebody reported it as public" : `Leaked: found in ${first.leak?.found ?? first.detail}`;
    case "decoy_used":
      return first.decoy?.used_at ? `Somebody used this decoy, ${agoMs(first.decoy.used_at)}` : "Somebody used this decoy";
    case "missing":
      return `Missing${inside}${first.owner ? `. Ask ${first.owner} for it` : ""}`;
    case "unread":
      return `Nobody used it in 90 days${inside && "," + inside}`;
    case "exposed":
      if (/^public certificate /.test(first.detail)) return `${where}'s certificate key is also somewhere more people read it. Give it a certificate of its own`;
      return `${where}'s value, ${/^also in [\w, -]+$/.test(first.detail) ? `also in ${listed(first.detail.slice(8).split(", ").map(nameOf))}` : "also set where more people read it"}`;
    case "production_unprotected":
      return "Checks and previews can read it";
    case "unreferenced":
      return `No repository here mentions it${inside && "," + inside}`;
    case "rotation_failing":
      // Why is one sentence, or is on the page of its rotation.
      return `A new one couldn't be made${inside}${full(plainly(first.detail, aboutIt?.(first))?.says)}`;
    case "revoke_failing":
      return `The old one isn't ended yet${inside}. roll keeps trying`;
    case "link_lapsed":
      return `Empty${inside}${full(plainly(first.detail, aboutIt?.(first))?.says) || ". Whoever linked it can't use what it comes from any more"}`;
    case "unplaced":
      return `Where it goes in a request isn't said, so its stand-in can end up in any header${inside && "," + inside}`;
    case "public":
      return "Its name puts it in the browser of every visitor";
    case "expired":
    case "expiring":
    case "certificate_expiring":
      // The server says the day as 2027-01-01.
      return first.detail.replace(/^./, (c) => c.toUpperCase()).replace(/\d{4}-\d\d-\d\d/, (day) => when(Date.parse(day + "T12:00:00"))) + inside;
    default:
      return first.detail ? first.detail.charAt(0).toUpperCase() + first.detail.slice(1) + inside : ISSUE_TITLE[t.issue] + inside;
  }
}
/** A sentence after another one, in a line that ends without a full stop. */
const full = (says: string | undefined) => (says ? `. ${says.replace(/\.$/, "")}` : "");
export const decoyWhere = (f: Finding) => f.decoy && decoyUse(f.decoy, agoMs);

/**
 * What the server says of a rename, for a person. It lists who names either slug
 * (`lee's role (staging), token ci (tok_1, staging), 2 more name staging or stage by its slug, …`):
 * whoever names the old one is let out, whoever names the new one is let in.
 */
export function renaming(said: string, from: string): string {
  const [list, rest] = said.split(/ name \S+ or \S+ by its slug/);
  if (rest === undefined) return upper(said);
  const found = [...list.matchAll(/(?:^|, )(.+?) \((?:[^\s(),]+, )?([^\s(),]+)\)(?=, |$)/g)].map((m) => ({ who: m[1].replace(/^(token|identity|group) /, "the $1 "), slug: m[2] }));
  const more = list.match(/(?:^|, )(\d+ more)$/)?.[1];
  const out = found.filter((f) => f.slug === from).map((f) => f.who);
  const into = found.filter((f) => f.slug !== from).map((f) => f.who);
  return [
    out.length && `${upper(listed(out))} still ${out.length === 1 ? "says" : "say"} ${from}, so ${out.length === 1 ? "it lets" : "they let"} nobody in until you change that.`,
    into.length && `${upper(listed(into))} ${into.length === 1 ? "says" : "say"} the new name already, and ${into.length === 1 ? "lets" : "let"} them in then.`,
    more && `The same goes for ${more}.`,
  ].filter(Boolean).join(" ");
}
