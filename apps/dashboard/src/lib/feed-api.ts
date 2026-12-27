/**
 * Client for Explore (`/v1/code/feed`, `/v1/code/trending`): what the people a viewer follows did,
 * what's moving in the repos they star, and the repositories and people gaining attention fastest.
 * The contract is docs/code/http-api.md, "Explore" (change both together); the ranking is
 * docs/code/feed.md.
 *
 * It has two places: a tab of a person's own Home (`/dashboard/explore`), read in their browser,
 * and a public page (`/explore`) of trending alone, which the server reads anonymously
 * (`feed-server.ts`).
 */

import type { Owner, Repo } from "./code-api";
import { appHref } from "./app-path";
import { call } from "./roll-api";
import { ago } from "./time";

// ── shapes ──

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
  /** Public repos made or active last, while there's little to rank: never shown as trending. */
  recent: Repo[];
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

export type FeedKind = "starred" | "created" | "opened" | "landed" | "released" | "followed" | "suggested";

/** Why an item is in this person's feed; `detail` is the person, repo, language or topic it names. */
export interface FeedReason {
  kind: "following" | "starred" | "contributed" | "similar" | "language" | "topic" | "trending" | "recent";
  detail: string;
}

export interface FeedItem {
  id: string;
  /** Unix seconds: the newest thing it rolls up. */
  at: number;
  kind: FeedKind;
  /** Who did it; empty for a repo's own day, a release and a suggestion. */
  actors: Owner[];
  /** What it's about, three at most: `count` says how many there are. */
  repos: Repo[];
  /** `followed`: who was, three at most. */
  owners: Owner[];
  /** `opened`: pull requests; `landed`: a person's changes, or a repo's pull requests; otherwise how many repos or people. */
  count: number;
  /** `opened`, `landed`: the newest of them, three at most. */
  changes: { number: number; title: string }[];
  /** `released`. */
  release: { tag: string; name: string } | null;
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

export const FEED_PATH = "/v1/code/feed";
export const SUGGESTIONS_PATH = "/v1/code/feed/suggestions";
/** The feed's page after `cursor`. */
export const feedAfter = (cursor: string) => call<Feed>("GET", `${FEED_PATH}?cursor=${enc(cursor)}`);
/** Not in this person's feed again. */
export const hideFromFeed = (what: { repo: string } | { owner: string }) => call<void>("POST", `${FEED_PATH}/hide`, what);

// ── the page (`/explore?tab=people&window=month`, `/dashboard/explore?tab=trending&language=Rust`) ──

/** Where it's shown: the tab of a person's Home, or the page for everyone. */
export type Place = "home" | "public";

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

/** The views a place has: the feed is a person's, so it's only on their Home. */
export const feedTabs = (place: Place): FeedTab[] => (place === "home" ? ["for-you", "trending", "people"] : ["trending", "people"]);

/** The view in an address: the place's first unless it asks for another it has. */
export function readFeedView(search: { tab?: unknown; window?: unknown; language?: unknown }, place: Place): FeedView {
  const tabs = feedTabs(place);
  return {
    tab: tabs.find((t) => t === search.tab) ?? tabs[0],
    window: WINDOWS.find((w) => w === search.window) ?? "week",
    language: typeof search.language === "string" ? search.language.trim() : "",
  };
}

/** A view's address; what's the default (the first view, this week, every language) stays out of it. */
export function feedHref(v: FeedView, place: Place): string {
  const q = new URLSearchParams();
  if (v.tab !== feedTabs(place)[0]) q.set("tab", v.tab);
  if (v.window !== "week" && v.tab !== "for-you") q.set("window", v.window);
  if (v.language && v.tab === "trending") q.set("language", v.language);
  const s = q.toString();
  return `${place === "home" ? appHref("/explore") : "/explore"}${s ? `?${s}` : ""}`;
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
 * What happened, after who did it: "starred 3 repositories", "landed 4 changes in". The sentence
 * ends in the item's repo or person when `named` (one repo, one person), which the page renders as
 * a link. A suggestion's sentence is why it's there.
 */
export function happened(item: FeedItem): { verb: string; named: boolean } {
  const repos = (verb: string) => (item.count > 1 ? { verb: `${verb} ${plural(item.count, "repository", "repositories")}`, named: false } : { verb, named: true });
  switch (item.kind) {
    case "starred":
      return repos("starred");
    case "created":
      return repos("created");
    case "opened":
      return { verb: `opened ${plural(item.count, "pull request")} in`, named: true };
    case "landed":
      // A repo's own day (no actors) reads "4 pull requests landed in".
      return { verb: item.actors.length ? `landed ${plural(item.count, "change")} in` : `${plural(item.count, "pull request")} landed in`, named: true };
    case "released":
      return { verb: "New release in", named: true };
    case "followed":
      return item.count > 1 ? { verb: `followed ${plural(item.count, "person", "people")}`, named: false } : { verb: "followed", named: true };
    case "suggested":
      return { verb: reasonText(item.reason), named: false };
  }
}

/** When it happened. A person's landings are known by their day alone (UTC). */
export function when(item: Pick<FeedItem, "kind" | "actors" | "at">, now: number): string {
  if (item.kind !== "landed" || !item.actors.length) return ago(item.at, now);
  const days = Math.max(0, Math.floor(now / 86_400) - Math.floor(item.at / 86_400));
  return days === 0 ? "today" : days === 1 ? "yesterday" : `${days}d ago`;
}

/** Why it's in the feed, under it: nothing where the sentence says so already. */
export function why(item: FeedItem): string | null {
  const { kind, detail } = item.reason;
  if (item.kind === "suggested" || (kind === "following" && item.actors.length)) return null;
  // The line above just named it.
  if (item.repos[0]?.full_name === detail && (kind === "starred" || kind === "contributed")) return kind === "starred" ? "You starred it" : "You land in it";
  return reasonText(item.reason);
}

/** What "Not interested" keeps out: the repos it's about, or the people. */
export const hides = (item: FeedItem): ({ repo: string } | { owner: string })[] => (item.kind === "followed" ? item.owners.map((o) => ({ owner: o.name })) : item.repos.map((r) => ({ repo: r.full_name })));

/** A list and its next page as one, each thing once. */
export const withPage = (feed: Feed, page: Feed): Feed => ({ ...page, items: [...feed.items, ...page.items.filter((i) => !feed.items.some((had) => had.id === i.id))] });

/** A reason, in words. */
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
      return "Trending this week";
    case "recent":
      return "Recently active on roll";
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
