import type { FindingKind, ReviewRow, ToolAction, Upstream } from "@/lib/mcp-gateway-api";
import { definitionText, refusedRow, seen } from "@/lib/mcp-gateway-api";

import { clockAt, dateAt } from "../trace";

import { why } from "../why";

/** roll's sentence about an error of the outside server's, up to where that server's own words begin. */
const theirs = /(the upstream answered JSON-RPC error -?\d+): ([\s\S]+)$/i;
export const withoutTheirs = (says: string) => says.replace(theirs, "$1");
/** It ended there. */
export const onlyCode = /^the upstream answered JSON-RPC error -?\d+$/i;
export const theirsIn = (says: string | null | undefined) => seen(says?.match(theirs)?.[2] ?? "") || undefined;
export const whyOf = (e: unknown) => {
  const says = why(e);
  const plain = withoutTheirs(says);
  return plain === says ? says : `${plain}.`;
};

const exact = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });
export const dated = (ms: number) => dateAt(ms / 1000);
/** The time today, and the day with it before that. */
export const when = (ms: number, now = Date.now()) => (dated(ms) === dated(now) ? clockAt(ms / 1000) : `${dated(ms)}, ${clockAt(ms / 1000)}`);
export const whenExactly = (ms: number) => `${dated(ms)}, ${exact.format(ms)}`;

export const groups: readonly (readonly [ToolAction, string])[] = [
  ["read", "Read"],
  ["write", "Write"],
  ["delete", "Delete"],
];
export const does: Record<ToolAction, string> = { read: "Reads", write: "Writes", delete: "Deletes" };

/** Agents can call it, as far as its own setting goes. */
export const allowed = (r: ReviewRow) => r.pinned !== undefined || r.listedAs !== undefined ? !r.curation?.hidden : false;
/** It's different from what was allowed, so nobody can call it until somebody decides. */
export const undecided = (r: ReviewRow) => r.state === "changed" && !r.curation?.hidden;
export const unusable = (r: ReviewRow) => r.state === "skipped" || (r.state === "new" && refusedRow(r));

/** What it does, in the server's own words: the first sentence. */
export function saysOf(r: ReviewRow) {
  const text = r.curation?.description ?? (r.now ?? r.pinned)?.description;
  if (typeof text !== "string") return "";
  return seen(text.trim().match(/^[\s\S]*?[.!?](?=\s|$)/)?.[0].replace(/\.$/, "") ?? text.trim());
}

type Arg = { name: string; says?: string; needed: boolean; /** Against what was allowed. */ is?: "new" | "changed" | "gone" };
type Schema = { properties?: Record<string, { description?: unknown }>; required?: unknown };
const schemaOf = (d: ReviewRow["now"]) => (d?.inputSchema ?? {}) as Schema;
const same = (a: unknown, b: unknown) => definitionText({ inputSchema: a }) === definitionText({ inputSchema: b });
/** What it takes, from its definition. */
export function argsOf(r: ReviewRow): Arg[] {
  const now = r.now ?? r.pinned;
  if (r.kind === "prompt") return ((now?.arguments ?? []) as { name: string; description?: string; required?: boolean }[]).map((a) => ({ name: a.name, says: a.description, needed: !!a.required }));
  const says = (a: { description?: unknown } | undefined) => (typeof a?.description === "string" ? a.description : undefined);
  const { properties = {}, required } = schemaOf(now);
  const was = r.state === "changed" ? (schemaOf(r.pinned).properties ?? {}) : properties;
  const needed = Array.isArray(required) ? required : [];
  return [
    ...Object.entries(properties).map(([name, a]): Arg => ({ name, says: says(a), needed: needed.includes(name), is: !(name in was) ? "new" : same(was[name], a) ? undefined : "changed" })),
    ...Object.entries(was)
      .filter(([name]) => !(name in properties))
      .map(([name, a]): Arg => ({ name, says: says(a), needed: false, is: "gone" })),
  ];
}
/** Whether a changed one has changes that its words and the names of what it takes don't tell. Those are told line by line. */
export function moreChanged(r: ReviewRow) {
  const rest = (d: ReviewRow["now"]) => {
    const { properties: _, ...schema } = schemaOf(d) as Record<string, unknown>;
    return definitionText({ ...d, description: undefined, inputSchema: schema }, r.kind);
  };
  return r.kind !== "tool" || argsOf(r).some((a) => a.is === "changed") || rest(r.pinned) !== rest(r.now);
}
/** A text in three parts, the middle one being what isn't in the one before. */
export function added(was: string, now: string): [string, string, string] {
  const [a, b] = [was.split(/(?<=\s)/), now.split(/(?<=\s)/)];
  let from = 0;
  while (from < a.length && from < b.length && a[from].trim() === b[from].trim()) from++;
  let end = 0;
  while (end < a.length - from && end < b.length - from && a[a.length - 1 - end].trim() === b[b.length - 1 - end].trim()) end++;
  return [b.slice(0, from).join(""), b.slice(from, b.length - end).join(""), b.slice(b.length - end).join("")];
}

export const found: Record<FindingKind, string> = {
  hidden_characters: "Characters nobody can see",
  instructions: "Tells the agent what to do",
  shadowing: "Names another tool, or takes its place",
  links: "Has a link or an address",
  asks_for_context: "Asks for the conversation",
  outsized: "Is unusually long",
};

/** The server's own words, as a whole sentence. */
export const sentence = (says: string) => `${says.slice(0, 1).toUpperCase()}${says.slice(1).replace(/[.\s]+$/, "")}.`;

/** How a call went, in a list: whoever stopped it is named. */
export function wentOf(outcome: string, server: string) {
  switch (outcome) {
    case "answered":
    case "reached":
      return "Answered";
    case "tool_error":
    case "upstream_error":
      return `Error from ${server}`;
    case "upstream_unreachable":
      return `${server} didn't answer`;
    case "upstream_busy":
      return `${server} was too busy`;
    case "upstream_asks":
      return `${server} asked something back`;
    case "upstream_rate_limited":
      return "Over the limit";
    case "hook_denied":
      return "Refused by your check";
    case "hook_failed":
      return "Your check didn't answer";
    case "credential_unavailable":
      return "The key couldn't be read";
    case "not_connected":
      return "Not signed in";
    case "reconnect":
      return "Has to sign in again";
    case "step_up":
      return `${server} wants more access`;
    case "no_person":
    case "not_personal":
      return "Needs a person's sign-in";
    case "issuer_changed":
      return "Its sign-in changed";
    case "held":
    case "reviewed":
      return "The tool changed";
    case "hidden":
      return "The tool is off";
    case "denied":
      return "Refused by roll";
    default:
      return "Failed";
  }
}
/** Who stopped a call and why, in a sentence: only what's written down with it, and never what it sent or got. */
export function whyFailed(outcome: string, server: string): string | undefined {
  switch (outcome) {
    case "answered":
      return undefined;
    case "reached":
      return `${server} answered. Whether that was an error isn't written down.`;
    case "tool_error":
    case "upstream_error":
      return `The error is ${server}'s own. Nothing here refused the call.`;
    case "upstream_unreachable":
      return `roll got no answer from ${server}. Nothing here refused the call.`;
    case "upstream_busy":
      return `${server} said it gets too many calls, so roll waits before it asks again.`;
    case "upstream_asks":
      return `${server} wanted to ask something before it answers, and roll can't pass that on.`;
    case "upstream_rate_limited":
      return "There were more calls than the limit in Settings allows, so roll stopped it.";
    case "hook_denied":
      return `Your own check, in Settings, refused it. ${server} didn't.`;
    case "hook_failed":
      return "Your own check, in Settings, didn't answer, and without its answer nothing goes through.";
    case "credential_unavailable":
      return `roll couldn't read the key for ${server}, so nothing was sent.`;
    case "not_connected":
      return `Whoever called hasn't signed in at ${server} yet, so nothing was sent.`;
    case "reconnect":
      return `The sign-in at ${server} stopped working. Whoever called has to sign in there again.`;
    case "step_up":
      return `${server} wants whoever called to sign in again and allow more.`;
    case "no_person":
    case "not_personal":
      return `Calls to ${server} go out with a person's own sign-in, and this one wasn't made for that person.`;
    case "issuer_changed":
      return `${server} signs people in somewhere else now, so roll sent nothing.`;
    case "held":
      return `${server} changed the tool after it was allowed. Nobody can call it until somebody decides.`;
    case "reviewed":
      return "Somebody changed what's allowed here while it was being called. Calling it again works.";
    case "hidden":
      return "Somebody turned the tool off here, so nothing was sent.";
    case "denied":
      return `roll refused it, not ${server}. The rule isn't written down with the call.`;
    case "failed":
      return "Why isn't written down with the call.";
    default:
      return `All that's written down is "${outcome.replaceAll("_", " ")}".`;
  }
}

export const leaving = (name: string) => `Sign out at ${name}? Your agents can't use it until you sign in again. Everybody else stays signed in.`;

/** A server of no project, with one key: roll's operator gave it, and nobody else's agents reach it. */
export const ROLLS_KEY = "Only the agents of whoever runs this roll, with the key they gave it.";
