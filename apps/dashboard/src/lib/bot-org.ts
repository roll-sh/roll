import { ORG_NAME } from "./orgs-api";
import type { BotRequest } from "./bots-api";

/**
 * An org from a chat (docs/code/bots.md §4.7): the card a person's own bot offers, "Create org
 * acme (Acme Inc.) with you as its admin", whose handle they can change before they say yes, and
 * what it came to.
 */

/** A handle as it's typed: lowercase, letters, digits and dashes only, at most 39. */
export function typedOrgHandle(s: string): string {
  return s
    .toLowerCase()
    .replace(/[^a-z0-9-]/g, "")
    .slice(0, 39);
}

/** Why a typed handle can't be one, in words; null when it can. */
export function orgHandleProblem(h: string): string | null {
  if (!h) return "Give it a handle.";
  return ORG_NAME.test(h) ? null : "Letters, digits and single dashes, not at the start or end.";
}

/** What an answered org card came to: the org made (its handle and name), why not, or a no. */
export type OrgOutcome = { made: { name: string; display_name: string } } | { error: string } | { declined: true } | { expired: true };

export function orgOutcome(r: BotRequest): OrgOutcome | null {
  if (!r.org || r.state === "open") return null;
  if (r.state === "expired") return { expired: true };
  if (r.answer?.option !== "create") return { declined: true };
  const o = r.answer.org;
  if (o && "error" in o) return { error: o.error };
  return o ? { made: o } : null;
}

/** "@ana's bot": a person's own bot outside their own space, as everyone sees it there. */
export function viaLabel(via: string): string {
  return `@${via}'s bot`;
}
