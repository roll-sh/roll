import { errorText } from "@/lib/error-text";
import { Unreachable } from "@/lib/roll-api";

/** What a person is told of something that failed: a sentence, and the exact answer where that wasn't one itself. */
export type Trouble = { says: string; exact?: string };

/** Nothing for a person: a code (`not_found`), a bare status, a page or an object, git's and GitHub's own words, a call of the API, or roll's fault by its number. */
const machine = /^(\S*|(no route for )?[A-Z]+ \/v\d\/.*|\d{3}( [A-Z].*)?|[<{[].*|(HTTP|github) \d.*|github \w+: .*|internal error\b.*)$/s;
/** Without the name of the field, with a capital unless it starts with a name or an address, and to its full stop. */
const sentence = (s: string) => {
  const bare = s.replace(/^((source|access|run|build)(\.\w+)+|allow_ips|firewall): /, "");
  return (/^(?!roll )[a-z]+('[a-z]+)?[ ,]/.test(bare) ? bare[0].toUpperCase() + bare.slice(1) : bare).replace(/([^.!?])$/, "$1.");
};
/** Without the sign-in an address in it holds. */
const safe = (s: string) => s.replace(/:\/\/[^\s/@]*@/g, "://");

/** `or`: what's said where the answer tells nobody anything. An error whose `cause` is a text has that as its exact answer. */
export function trouble(e: unknown, or: string): Trouble {
  const { status, code } = (e ?? {}) as { status?: number; code?: string };
  const raw = safe(errorText(e).trim());
  if (e instanceof Error && typeof e.cause === "string") return { says: sentence(raw), exact: safe(e.cause).slice(0, 600) };
  if (raw.startsWith("Not confirmed")) return { says: "You didn't confirm it's you, so nothing changed." };
  if (status !== 500 && !machine.test(raw) && (!(e instanceof TypeError) || e instanceof Unreachable)) return { says: sentence(raw) };
  const is = (at: number, ...codes: string[]) => status === at || codes.includes(code ?? raw) || raw.startsWith(`${at}`);
  const says = is(401, "unauthorized") ? "You're signed out here. Sign in again." : is(403, "forbidden") ? "Your role here doesn't allow that." : is(429, "too_many_requests") ? "That was too much at once. Wait a moment, then try again." : or;
  // A mistake in this page's own code: its words help nobody who reads them here.
  if (e instanceof TypeError && !(e instanceof Unreachable)) return { says };
  return { says, exact: (status && !raw.startsWith(`${status}`) ? `${status} ${raw}` : raw).slice(0, 600) || undefined };
}

/** The same of something that couldn't be read, whose name stands over it. */
export const unread = (e: unknown) => trouble(e, (e as { status?: number } | null)?.status === 404 || /^(404\b|not_found$)/.test(errorText(e).trim()) ? "roll couldn't find it." : "Something went wrong on roll's side.");
