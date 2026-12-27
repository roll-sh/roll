/**
 * Everything a call sends, for whoever says yes to it (a bot's card in its chat, the approvals page):
 * a line a field, nothing left out, and what roll hid, cut or didn't keep named as that. Whoever
 * sends the call picks its fields and values, so none of them may hide another, or look like roll's
 * own words.
 */

/** One line: a field by the way to it, and its value. */
export interface SentLine {
  name: string;
  value: string;
  /** roll's own word in the value's place ("hidden", "yes", "none"), told apart from a value that reads the same. */
  said: boolean;
}

/** Characters nobody sees, or that turn the text beside them around. */
const UNSEEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\u034f\u115f\u1160\u2800\u3164\uffa0\u{e0000}-\u{e0fff}]/gu;
/** Enough empty lines or spaces to push what follows out of sight. */
const GAP = /(?:\n[^\S\n]*){4,}|\s{80,}/;
const code = (c: string) => {
  const n = c.codePointAt(0)!.toString(16);
  return n.length > 4 ? `\\u{${n}}` : `\\u${n.padStart(4, "0")}`;
};
/** Text with what can't be seen written out: `\u202e`. */
export const shown = (s: string): string => s.replace(UNSEEN, (c) => (c === "\n" || c === "\t" ? c : code(c)));
/** [`shown`], and in quotes where it's mostly space. */
export const seen = (s: string): string => shown(GAP.test(s) ? JSON.stringify(s) : s.replaceAll("\r\n", "\n"));

/** What roll-access leaves of a value it hides, of one it cuts, and of a list's or an object's end. */
const HIDDEN = /^\[redacted(?:, (\d+) bytes)?\]$/;
const CUT = /^([\s\S]*)… \((\d+) bytes\)$/;
const MORE = /^… \((\d+) more\)$/;
/** roll's own words here: a value that reads the same is in quotes. */
const WORDS = /^(none|yes|no|empty|nothing|hidden|hidden, .*|cut here.*|and \d+ more.*|\d+ (characters|bytes), .*)$/i;

const plain = (v: unknown) => v === null || typeof v !== "object";
const kept = (v: unknown) => !(typeof v === "string" && (HIDDEN.test(v) || CUT.test(v) || MORE.test(v) || v === "…"));
/** Whether nothing in `v` was hidden, cut or left out. */
export const whole = (v: unknown): boolean => (v !== null && typeof v === "object" ? Object.entries(v).every(([k, x]) => k !== "…" && whole(x)) : kept(v));
/** A value in a list, with an edge nobody would see, or that reads as roll's word: in quotes. In a list, so is text that reads as a number, a yes or nothing (`"5"`, `"null"`). */
const quoted = (v: unknown, list: boolean) =>
  typeof v !== "string" ? String(v) : seen(v === "" || v !== v.trim() || WORDS.test(v) || (list && (/[\s,"]/.test(v) || /^(null|true|false|[-+.\d]+(e[-+]?\d+)?)$/i.test(v))) ? JSON.stringify(v) : v);
/** An id with the name its owner gave it, which can be anybody's: `Shop (prj_1)`. */
const both = (name: string | undefined, id: string) => (name === undefined ? quoted(id, false) : `${quoted(name, false)} (${quoted(id, false)})`);
/** A command's word, in quotes where nobody could tell where it ends: `SET "a b"` isn't `SET a b`. */
export const word = (w: unknown): string => (typeof w === "string" ? seen(/^[^\s"]+$/.test(w) ? w : JSON.stringify(w)) : (JSON.stringify(w) ?? "null"));
/** What roll-access puts at the end of an object it kept only the start of. */
const ends = (k: string, x: unknown) => k === "…" && typeof x === "string" && MORE.test(x);
const nameOf = (k: string) => (k.trim() ? seen(k).replaceAll("_", " ") : JSON.stringify(k));

/** `v` and everything in it. `named`: a name for an id, where there is one. */
export function linesOf(v: unknown, at: string[], named: (value: string) => string | undefined = () => undefined): SentLine[] {
  const name = at.join(" ");
  const said = (value: string) => [{ name, value, said: true }];
  if (v === null || v === undefined) return said("none");
  if (typeof v === "boolean") return said(v ? "yes" : "no");
  if (typeof v === "string") {
    if (!v) return said("empty");
    if (v === "…") return said("cut here, there's more in it");
    const hidden = HIDDEN.exec(v);
    if (hidden) return said(hidden[1] ? `hidden, ${hidden[1]} bytes` : "hidden");
    const more = MORE.exec(v);
    if (more) return said(`and ${more[1]} more, not kept`);
    const cut = CUT.exec(v);
    if (cut) return [{ name, value: seen(cut[1]), said: false }, { name: "", value: `cut here, ${cut[2]} bytes in all`, said: true }];
    return [{ name, value: both(named(v), v), said: false }];
  }
  if (plain(v)) return [{ name, value: String(v), said: false }];
  const items = Array.isArray(v) ? v : null;
  if (items?.length && items.every((x) => plain(x) && kept(x))) {
    // A command reads as it's typed; any other list with commas.
    return [{ name, value: at.at(-1) === "command" ? items.map(word).join(" ") : items.map((x) => quoted(x, true)).join(", "), said: false }];
  }
  const entries = items ? items.map((x, i) => [String(i + 1), x] as const) : Object.entries(v as object);
  return entries.length ? entries.flatMap(([k, x]) => linesOf(x, ends(k, x) ? at : [...at, nameOf(k)], named)) : said("nothing");
}

/** Every field of an object, by its name. */
export const fieldsOf = (o: object, named?: (value: string) => string | undefined): SentLine[] => Object.entries(o).flatMap(([k, v]) => linesOf(v, [ends(k, v) ? "besides" : nameOf(k)], named));

/** Everything in a body. One that isn't JSON is kept as its size alone. */
export function fieldLines(args: unknown, named?: (value: string) => string | undefined): SentLine[] {
  if (args === null || args === undefined) return [];
  if (plain(args) || Array.isArray(args)) return linesOf(args, ["sends"], named);
  const fields = Object.entries(args as object);
  if (fields.length === 1 && fields[0][0] === "bytes" && typeof fields[0][1] === "number") return [{ name: "sends", value: `${fields[0][1]} bytes, not kept`, said: true }];
  return fieldsOf(args as object, named);
}

/** A header that changes what a call does: in roll's words, or `sent with <header>` and its value. */
export interface Carried {
  says: string;
  value?: string;
}

/** Those roll has words for, a sentence each: "Goes past the deploy freeze…". */
export const carriedSaid = (all: Carried[] | null | undefined): string[] => (all ?? []).filter((c) => c.value === undefined).map((c) => shown(c.says[0].toUpperCase() + c.says.slice(1)));
/** The others, each with its value. A card in a chat gets none of the values. */
export const carriedLines = (all: Carried[] | null | undefined): SentLine[] =>
  (all ?? []).flatMap(({ says, value }) => (value === undefined ? [] : value === "…" ? [{ name: shown(says), value: "not shown here", said: true }] : linesOf(value, [shown(says)])));

/** What a call's path names besides the one resource and the environment that are said already. */
export function pathLines(c: { route: string; path?: string }, resource: string | null | undefined, environment?: string | null): SentLine[] {
  if (!c.path) return [];
  // A card gets the route where the path holds more than names; any other path like that is told whole.
  if (c.path.includes("{")) return c.path === c.route ? [] : [{ name: "path", value: seen(c.path), said: false }];
  const path = c.path.split("/");
  // Each is left out once: a user called as their host is still named.
  const told = (resource ?? "").split("/").filter(Boolean);
  const names = told.length;
  let place = environment ?? null;
  return c.route.split("/").flatMap((s, i) => {
    const part = /^\{(\*?)(\w+)\}$/.exec(s);
    const raw = part?.[1] ? path.slice(i).join("/") : path[i];
    if (!part || !raw) return [];
    let value = raw;
    try {
      value = decodeURIComponent(raw);
    } catch {
      // Not an encoding: as it is.
    }
    if (value === resource && told.length === names) return (told.length = 0), [];
    // git asks for `shop.git`.
    if (value === told[0] || (part[2] === "repo" && value === `${told[0]}.git`)) return told.shift(), [];
    if (place && value === place && /^env/.test(part[2])) return (place = null), [];
    return [{ name: part[2].replaceAll("_", " "), value: quoted(value, false), said: false }];
  });
}
