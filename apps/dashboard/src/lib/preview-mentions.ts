/**
 * `@mentions` in a preview's notes (docs/previews.md, "Mentions"): whom the composer suggests, how
 * a pick goes into the text, and how a note's words show the people it names. roll decides whom a
 * mention reaches (`roll_previews::notes::mentioned`: a member who can open the project's
 * previews, checked again when the mail goes); this only helps write and read them.
 */

import type { Member } from "./workspace-api";

/** A mention: `@` not inside a word (`ada@example.com` names nobody), then a handle's letters. */
const MENTION = /(^|[^\p{L}\p{N}_.@/-])@([A-Za-z0-9-]+)/gu;

/** The `@handle` being typed just before `caret`, if any: where its `@` is and what follows it. */
export function mentionAt(text: string, caret: number): { start: number; query: string } | undefined {
  const m = text.slice(0, caret).match(/(?:^|[^\p{L}\p{N}_.@/-])@([A-Za-z0-9-]{0,39})$/u);
  return m ? { start: caret - m[1].length - 1, query: m[1].toLowerCase() } : undefined;
}

/** Whether a member's role opens the project's previews, as roll checks before it mails a mention
 * (an admin or owner, a developer whose environments take in `preview`; never a viewer). */
export function opensPreviews(m: Member): boolean {
  if (m.inactive) return false;
  if (m.role === "admin" || m.role === "owner") return true;
  if (m.role !== "developer") return false;
  return m.environments === null || m.environments.some((e) => e === "preview" || (e.length > 1 && e.endsWith("*") && "preview".startsWith(e.slice(0, -1))));
}

/** The members to suggest for `query`: those who open previews, whose handle starts with it, then
 * those whose handle has it, at most `most`. */
export function suggest(members: Member[], query: string, most = 6): Member[] {
  const q = query.toLowerCase();
  const can = members.filter(opensPreviews);
  const starts = can.filter((m) => m.handle.toLowerCase().startsWith(q));
  const has = can.filter((m) => !starts.includes(m) && m.handle.toLowerCase().includes(q));
  return [...starts, ...has].slice(0, most);
}

/** `text` with the `@…` from `start` to `caret` replaced by `@handle `, and where the caret goes. */
export function pickMention(text: string, start: number, caret: number, handle: string): { text: string; caret: number } {
  const after = text.slice(caret).replace(/^[A-Za-z0-9-]*/, "");
  const spaced = after.startsWith(" ");
  const put = `@${handle}${spaced ? "" : " "}`;
  return { text: text.slice(0, start) + put + after, caret: start + put.length + (spaced ? 1 : 0) };
}

/** A note's words in parts, each `@handle` of `known` (the project's members' handles, lowercase)
 * its own part to show as a mention; the rest as written. Text only: a note is never HTML. */
export function mentionParts(text: string, known: ReadonlySet<string>): { text: string; mention: boolean }[] {
  const parts: { text: string; mention: boolean }[] = [];
  let from = 0;
  for (const m of text.matchAll(MENTION)) {
    const handle = m[2].replace(/-+$/, "");
    if (m[2].length > 39 || !known.has(handle.toLowerCase())) continue;
    const at = (m.index ?? 0) + m[1].length;
    if (at > from) parts.push({ text: text.slice(from, at), mention: false });
    parts.push({ text: `@${handle}`, mention: true });
    from = at + 1 + handle.length;
  }
  if (from < text.length) parts.push({ text: text.slice(from), mention: false });
  return parts;
}
