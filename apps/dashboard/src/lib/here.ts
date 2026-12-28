/**
 * Where a message was written from, so a bot or an orchestrator knows what "this" is. It goes as
 * the message's last line, a quote with the page's name, its address and what it is:
 *
 *     > Asked from [api](/dashboard/agents/project/prj_1): a project on ada-mbp, acme/api
 *
 * The one asked reads it with the message; a transcript shows it as a link under the words
 * (`saidFrom`), never as part of them.
 */

export interface Here {
  /** The page's own name: "api", "cache · Redis". */
  name: string;
  /** Its address in the dashboard, without a query. */
  href: string;
  /** What it is, for the one asked: "a project on ada-mbp, acme/api". */
  what?: string;
}

/** Longer than this and it's more about the page than the message. */
const NAME = 80;
const WHAT = 600;
const LINE = "> Asked from [";
const PARTS = /^([^\]]*)\]\((\/[^\s)]*)\)(?:: (.*))?$/;

const cut = (s: string, n: number) => (s.length > n ? `${s.slice(0, n - 1).trimEnd()}…` : s);
const plain = (s: string) => s.replace(/\s+/g, " ").trim();

/** The message with where it was written from as its last line. */
export function sayFrom(message: string, here: Here | null | undefined): string {
  if (!here) return message;
  const name = cut(plain(here.name).replace(/[[\]]/g, ""), NAME);
  const what = here.what ? cut(plain(here.what), WHAT) : "";
  return `${message}\n\n> Asked from [${name}](${here.href})${what ? `: ${what}` : ""}`;
}

/** A message's own words, and where they were written from. A line cut short (a chat's last words in the roster) is only left out. */
export function saidFrom(message: string): { text: string; from: Here | null } {
  const at = message.lastIndexOf(LINE);
  if (at < 1 || !/\s/.test(message[at - 1]!)) return { text: message, from: null };
  const rest = message.slice(at + LINE.length);
  const m = PARTS.exec(rest);
  // Something somebody wrote under a line like ours: all of it is theirs.
  if (!m && rest.includes("\n")) return { text: message, from: null };
  return { text: message.slice(0, at).trimEnd(), from: m ? { name: m[1]!, href: m[2]!, ...(m[3] ? { what: m[3] } : {}) } : null };
}
