/**
 * The commits page's filters (GitHub's author and date range, and a message search), as the page's
 * address holds them and as the API takes them (`GET …/log`).
 */

export interface CommitFilter {
  /** The author's name or email holds it. */
  author?: string;
  /** The message holds it. */
  q?: string;
  /** Whole days, `YYYY-MM-DD` (UTC), both included. */
  since?: string;
  until?: string;
}

const DAY = /^\d{4}-\d{2}-\d{2}$/;
const text = (v: unknown) => (typeof v === "string" && v.trim() ? v.trim().slice(0, 200) : undefined);
const day = (v: unknown) => (typeof v === "string" && DAY.test(v) && !Number.isNaN(Date.parse(`${v}T00:00:00Z`)) ? v : undefined);

/** The filters an address asks for (anything else ignored). */
export function readFilter(s: object): CommitFilter {
  const r = s as Record<string, unknown>;
  const f: CommitFilter = { author: text(r.author), q: text(r.q), since: day(r.since), until: day(r.until) };
  return Object.fromEntries(Object.entries(f).filter(([, v]) => v !== undefined));
}

export const filtering = (f: CommitFilter) => !!(f.author || f.q || f.since || f.until);

/** What the API takes: the days as unix seconds, `until` through the end of its day. */
export function filterQuery(f: CommitFilter): { author?: string; q?: string; since?: number; until?: number } {
  const at = (d: string) => Date.parse(`${d}T00:00:00Z`) / 1000;
  return {
    author: f.author,
    q: f.q,
    since: f.since ? at(f.since) : undefined,
    until: f.until ? at(f.until) + 86_400 : undefined,
  };
}

/** The commits page's address: its path, filters and page. */
export function commitsUrl(repo: string, rev: string, o: CommitFilter & { path?: string; cursor?: string; at?: string }): string {
  const q = new URLSearchParams();
  // `at`: the name a followed file had where `cursor` goes on (its history past a rename).
  for (const k of ["path", "author", "q", "since", "until", "cursor", "at"] as const) if (o[k]) q.set(k, o[k]!);
  const s = q.toString();
  return `/${repo}/commits/${encodeURIComponent(rev)}${s ? `?${s}` : ""}`;
}
