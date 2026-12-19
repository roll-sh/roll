/**
 * The pull request and issue lists' search boxes, read as GitHub's: words search titles, and
 * qualifiers narrow (`author:ana label:"needs review" review-requested:@me is:draft`,
 * `assignee:bo no:assignee`, `milestone:3 no:milestone`, `sort:updated-desc`). What roll code's lists take (`GET …/changes`'s and `GET …/work`'s
 * parameters); `@me` is whoever asks.
 */

export interface ChangeQuery {
  /** The words left: the title holds them. */
  q?: string;
  author?: string;
  label?: string;
  review_requested?: string;
  draft?: boolean;
  /** A name, `@me`, or `none` (GitHub's `no:assignee`). */
  assignee?: string;
  /** A milestone's number, `none` (`no:milestone`) or `*` (in any). */
  milestone?: string;
  /** GitHub's `sort:updated-desc`: `created`, `updated` or `comments`, and which way. */
  sort?: SortKey;
  direction?: "asc" | "desc";
}

export interface WorkQuery {
  /** The words left: the title holds them. */
  q?: string;
  author?: string;
  label?: string;
  /** A name, `@me`, or `none` (GitHub's `no:assignee`). */
  assignee?: string;
  /** A milestone's number, `none` (`no:milestone`) or `*` (in any). */
  milestone?: string;
  /** GitHub's `sort:updated-desc`: `created`, `updated` or `comments`, and which way. */
  sort?: SortKey;
  direction?: "asc" | "desc";
}

export type SortKey = "created" | "updated" | "comments";

/** A `sort:` value (GitHub's): `updated`, `updated-asc`, `comments-desc`… */
function sortOf(v: string): { sort: SortKey; direction: "asc" | "desc" } | undefined {
  const m = /^(created|updated|comments)(?:-(asc|desc))?$/i.exec(v);
  return m ? { sort: m[1].toLowerCase() as SortKey, direction: (m[2]?.toLowerCase() as "asc" | "desc" | undefined) ?? "desc" } : undefined;
}

/** The orders the lists' Sort menu offers (GitHub's), as their `sort:` qualifier. */
export const SORTS: { value: string; label: string }[] = [
  { value: "created-desc", label: "Newest" },
  { value: "created-asc", label: "Oldest" },
  { value: "comments-desc", label: "Most commented" },
  { value: "comments-asc", label: "Least commented" },
  { value: "updated-desc", label: "Recently updated" },
  { value: "updated-asc", label: "Least recently updated" },
];

/** The search `q` with its `sort:` qualifier replaced (`value` null: none, the list's own order). */
export function withSort(q: string | undefined, value: string | null): string {
  const rest = (q ?? "").replace(/(^|\s)sort:\S+/gi, " ").replace(/\s+/g, " ").trim();
  return [rest, value ? `sort:${value}` : ""].filter(Boolean).join(" ");
}

/** The `sort:` qualifier a search names (`created-desc` for a bare `sort:created`), if any. */
export function sortIn(q: string | undefined): string | null {
  const s = parseChangeQuery(q);
  return s.sort ? `${s.sort}-${s.direction ?? "desc"}` : null;
}

/** A `milestone:` value the lists take: a number (`#3` too), `none` or `*`. */
const milestoneOf = (v: string) => (/^#?\d+$/.test(v) ? v.replace("#", "") : /^(none|\*)$/i.test(v) ? v.toLowerCase() : undefined);

interface Qualifier {
  not: boolean;
  key: string;
  value: string;
  /** As typed, for when it's part of the title after all (`fix: login`). */
  whole: string;
}

// A qualifier's value is one word or a quoted phrase; `-is:draft` is GitHub's "not a draft".
const TOKEN = /(-?)([a-z_-]+):(?:"([^"]*)"|(\S+))|"([^"]*)"|(\S+)/gi;

/** Calls `take` with each qualifier, which answers whether it knew it; the rest are title words. */
function read(text: string | undefined, take: (q: Qualifier) => boolean): string | undefined {
  const words: string[] = [];
  for (const m of (text ?? "").matchAll(TOKEN)) {
    const [whole, not, key, quoted, bare, phrase, word] = m;
    if (word !== undefined || phrase !== undefined) words.push(word ?? phrase);
    // A negation the lists can't ask (`-label:bug`) stays words rather than meaning its opposite.
    else if ((not && key.toLowerCase() !== "is") || !take({ not: not === "-", key: key.toLowerCase(), value: (quoted ?? bare ?? "").trim(), whole })) words.push(whole);
  }
  return words.join(" ").trim() || undefined;
}

// `is:pr`, `is:issue` and `is:open` say what the page and its tabs already do.
const SAID = /^(pr|pull-request|issue|open|closed|merged|landed|done)$/i;

export function parseChangeQuery(text: string | undefined): ChangeQuery {
  const out: ChangeQuery = {};
  const q = read(text, ({ not, key, value }) => {
    if (!value) return false;
    if (key === "author") out.author = value;
    else if (key === "label") out.label = value;
    else if (key === "review-requested" || key === "review_requested") out.review_requested = value;
    else if (key === "assignee") out.assignee = value;
    else if (key === "no" && value.toLowerCase() === "assignee") out.assignee = "none";
    else if (key === "milestone" && milestoneOf(value)) out.milestone = milestoneOf(value);
    else if (key === "no" && value.toLowerCase() === "milestone") out.milestone = "none";
    else if (key === "sort" && sortOf(value)) Object.assign(out, sortOf(value));
    else if (key === "is" && value.toLowerCase() === "draft") out.draft = !not;
    else if (key === "draft" && /^(true|false)$/i.test(value)) out.draft = value.toLowerCase() === "true";
    else return key === "is" && SAID.test(value);
    return true;
  });
  if (q) out.q = q;
  return out;
}

export function parseWorkQuery(text: string | undefined): WorkQuery {
  const out: WorkQuery = {};
  const q = read(text, ({ key, value }) => {
    if (!value) return false;
    if (key === "author") out.author = value;
    else if (key === "label") out.label = value;
    else if (key === "assignee") out.assignee = value;
    else if (key === "no" && value.toLowerCase() === "assignee") out.assignee = "none";
    else if (key === "milestone" && milestoneOf(value)) out.milestone = milestoneOf(value);
    else if (key === "no" && value.toLowerCase() === "milestone") out.milestone = "none";
    else if (key === "sort" && sortOf(value)) Object.assign(out, sortOf(value));
    else return key === "is" && SAID.test(value);
    return true;
  });
  if (q) out.q = q;
  return out;
}

const isMe = (v: string | undefined) => v?.toLowerCase() === "@me";

/** Whether a search names the viewer (`@me`): only their own session can answer it. */
export function namesViewer(text: string | undefined): boolean {
  const c = parseChangeQuery(text);
  const w = parseWorkQuery(text);
  return isMe(c.author) || isMe(c.review_requested) || isMe(c.assignee) || isMe(w.assignee);
}

/** A name a list's qualifier asks for, `@me` as the viewer's handle (none: nobody matches). */
export function nameFor(v: string, me: string | null): string | null {
  return isMe(v) ? me : v;
}

/** Whether an issue the board already has matches a search (the writer's board filters here). */
export function workMatches(
  w: { title: string; number: number; labels: string[]; author?: { name: string } | null; assignee?: { name: string } | null; milestone?: { number: number } | null },
  query: WorkQuery,
  me: string | null,
): boolean {
  const same = (a: string | undefined, b: string | null) => a !== undefined && b !== null && a.toLowerCase() === b.toLowerCase();
  if (query.label && !w.labels.some((l) => l.toLowerCase() === query.label!.toLowerCase())) return false;
  if (query.author && !same(w.author?.name, nameFor(query.author, me))) return false;
  if (query.assignee?.toLowerCase() === "none") {
    if (w.assignee) return false;
  } else if (query.assignee && !same(w.assignee?.name, nameFor(query.assignee, me))) return false;
  if (query.milestone === "none" ? w.milestone : query.milestone === "*" ? !w.milestone : query.milestone && String(w.milestone?.number) !== query.milestone) return false;
  if (!query.q) return true;
  const words = query.q.toLowerCase().split(/\s+/);
  const text = [w.title, `#${w.number}`, ...w.labels].join(" ").toLowerCase();
  return words.every((word) => text.includes(word));
}
