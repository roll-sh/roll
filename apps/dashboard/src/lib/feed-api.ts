/**
 * Client for roll code's feed and trending (`/v1/code/feed`, `/v1/code/trending`): what the people
 * a viewer follows did, what's moving in the repos they star, and the repositories and people
 * gaining attention fastest. The contract and the ranking are docs/code/feed.md; the types below
 * are its shapes. Change both together.
 *
 * Trending is public and the same for everyone, so the server reads it anonymously
 * (`feed-server.ts`) and a signed-in browser reads it again as the viewer (`feed-data.ts`), for
 * what they starred and who they follow. The feed itself is a person's: only their browser asks.
 */

import type { Owner, Repo } from "./code-api";
import { call, callQuiet } from "./roll-api";

// ── shapes (docs/code/feed.md, "HTTP") ──

export const WINDOWS = ["day", "week", "month"] as const;
export type Window = (typeof WINDOWS)[number];

export interface TrendingRepo {
  rank: number;
  repo: Repo;
  stars_gained: number;
  landings: number;
  contributors: number;
  /** Stars a day over the window, oldest first (hours for `day`). */
  daily: number[];
  /** Up to three who landed in it in the window. */
  people: Owner[];
}

export interface Trending {
  window: Window;
  computed_at: number;
  items: TrendingRepo[];
  /** The main languages in this window's list, most repos first. */
  languages: string[];
}

export interface TrendingPerson {
  rank: number;
  owner: Owner;
  followers_gained: number;
  landings: number;
  /** Their public repo that gained the most. */
  repo: Repo | null;
  viewer_follows: boolean;
}

export interface TrendingPeople {
  window: Window;
  computed_at: number;
  items: TrendingPerson[];
}

export type FeedKind = "starred" | "created" | "opened" | "landed" | "followed" | "suggested";

/** Why an item is in this person's feed; `detail` is the person, repo, language or topic it names. */
export interface FeedReason {
  kind: "following" | "starred" | "contributed" | "similar" | "language" | "topic" | "trending";
  detail: string;
}

export interface FeedItem {
  id: string;
  /** Unix seconds: the newest thing it rolls up. */
  at: number;
  kind: FeedKind;
  /** Who did it; empty for a repo's own landings and for a suggestion. */
  actors: Owner[];
  repos: Repo[];
  /** `followed`: who was followed. */
  owners: Owner[];
  /** `opened`, `landed`: how many pull requests. */
  count: number;
  reason: FeedReason;
}

export interface Feed {
  items: FeedItem[];
  next: string | null;
  as_of: number;
  /** Nothing to go on yet: the items are trending and suggestions. */
  cold: boolean;
}

export interface Suggestions {
  repos: { repo: Repo; reason: FeedReason }[];
  people: { owner: Owner; reason: FeedReason }[];
}

// ── calls ──

const enc = encodeURIComponent;

export const trendingPath = (window: Window, language = "") => `/v1/code/trending?window=${window}${language ? `&language=${enc(language)}` : ""}`;
export const trendingPeoplePath = (window: Window) => `/v1/code/trending/people?window=${window}`;

/** As the viewer, quietly: a session that ended reads as nobody, never a prompt on a public page. */
export const viewerFeed = {
  trending: (window: Window, language = "") => callQuiet<Trending>(trendingPath(window, language)),
  people: (window: Window) => callQuiet<TrendingPeople>(trendingPeoplePath(window)),
  feed: (cursor?: string) => callQuiet<Feed>(`/v1/code/feed${cursor ? `?cursor=${enc(cursor)}` : ""}`),
  suggestions: () => callQuiet<Suggestions>("/v1/code/feed/suggestions"),
  hide: (what: { repo: string } | { owner: string }) => call<void>("POST", "/v1/code/feed/hide", what),
};

// ── the page (`/feed?tab=trending&window=month&language=Rust`) ──

export type FeedTab = "for-you" | "trending" | "people";

export const TAB_LABEL: Record<FeedTab, string> = { "for-you": "For you", trending: "Trending", people: "People" };
export const WINDOW_LABEL: Record<Window, string> = { day: "Today", week: "This week", month: "This month" };
/** The window inside a sentence: "+12 this week". */
export const WINDOW_WORDS: Record<Window, string> = { day: "today", week: "this week", month: "this month" };

export interface FeedView {
  tab: FeedTab;
  window: Window;
  language: string;
}

/** The tabs this viewer gets: the feed is a person's, so it's there only for someone signed in. */
export const feedTabs = (signedIn: boolean): FeedTab[] => (signedIn ? ["for-you", "trending", "people"] : ["trending", "people"]);

/** The page's view from its query: the first tab the viewer has unless they asked for another of theirs. */
export function readFeedView(search: { tab?: string; window?: string; language?: string }, signedIn: boolean): FeedView {
  const tabs = feedTabs(signedIn);
  return {
    tab: tabs.find((t) => t === search.tab) ?? tabs[0],
    window: WINDOWS.find((w) => w === search.window) ?? "week",
    language: (search.language ?? "").trim(),
  };
}

/** The page at a view; what's the default (the first tab, this week, every language) stays out of the address. */
export function feedHref(v: FeedView, signedIn: boolean): string {
  const q = new URLSearchParams();
  if (v.tab !== feedTabs(signedIn)[0]) q.set("tab", v.tab);
  if (v.window !== "week") q.set("window", v.window);
  if (v.language && v.tab === "trending") q.set("language", v.language);
  const s = q.toString();
  return `/feed${s ? `?${s}` : ""}`;
}

// ── an item, in words ──

const called = (o: Owner) => o.display_name || o.name;

/** Names as a sentence's subject: "ada", "ada and grace", "ada, grace and 2 others". */
export function names(people: Owner[]): string {
  const [a, b, ...rest] = people.map(called);
  if (!a) return "";
  if (!b) return a;
  if (rest.length === 0) return `${a} and ${b}`;
  return `${a}, ${b} and ${rest.length} ${rest.length === 1 ? "other" : "others"}`;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

/**
 * What happened, after who did it: "starred 3 repositories", "landed 4 pull requests in". The
 * sentence ends in the item's repo or person when `named` (one repo, one person), which the page
 * renders as a link.
 */
export function happened(item: FeedItem): { verb: string; named: boolean } {
  const many = item.repos.length > 1;
  switch (item.kind) {
    case "starred":
      return many ? { verb: `starred ${plural(item.repos.length, "repository", "repositories")}`, named: false } : { verb: "starred", named: true };
    case "created":
      return many ? { verb: `created ${plural(item.repos.length, "repository", "repositories")}`, named: false } : { verb: "created", named: true };
    case "opened":
      return { verb: `opened ${plural(item.count, "pull request")} in`, named: true };
    case "landed":
      // A repo's own day (no actors) reads "4 pull requests landed in".
      return item.actors.length ? { verb: `landed ${plural(item.count, "pull request")} in`, named: true } : { verb: `${plural(item.count, "pull request")} landed in`, named: true };
    case "followed":
      return item.owners.length > 1 ? { verb: `followed ${plural(item.owners.length, "person", "people")}`, named: false } : { verb: "followed", named: true };
    case "suggested":
      return { verb: "Suggested for you", named: false };
  }
}

/** Why it's here, as the page says it under the item. */
export function reasonText(r: FeedReason): string {
  switch (r.kind) {
    case "following":
      return `You follow ${r.detail}`;
    case "starred":
      return `You starred ${r.detail}`;
    case "contributed":
      return `You landed in ${r.detail}`;
    case "similar":
      return `Popular with people who starred ${r.detail}`;
    case "language":
      return `Because you work in ${r.detail}`;
    case "topic":
      return `Because you star ${r.detail}`;
    case "trending":
      return r.detail ? `Trending in ${r.detail}` : "Trending";
  }
}

/** Why a person is suggested: the reason is about them, not about something they did. */
export function personReason(r: FeedReason): string {
  if (r.kind === "following") return `Followed by ${r.detail}`;
  if (r.kind === "contributed" || r.kind === "starred") return `Lands in ${r.detail}`;
  return reasonText(r);
}

/** A gain as the lists show it: "+1,204". */
export const gained = (n: number) => `+${n.toLocaleString("en-US")}`;
