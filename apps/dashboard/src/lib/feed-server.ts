/**
 * Trending for the public `/explore` page, read on the server: anonymously, which is all trending
 * is (public repos, one list for everyone). Someone signed in has the tab on their Home instead.
 */

import { createServerFn } from "@tanstack/react-start";
import { trendingPath, trendingPeoplePath, WINDOWS, type Trending, type TrendingPeople, type Window } from "./feed-api";
import { serverApi } from "./roll-api";

export interface TrendingPage {
  /** Null where this roll has no feed (an older daemon, or roll code is off). */
  repos: Trending | null;
  people: TrendingPeople | null;
}

async function read<T>(path: string): Promise<T | null> {
  try {
    const res = await fetch(`${serverApi()}${path}`, { cache: "no-store" });
    return res.ok ? ((await res.json()) as T) : null;
  } catch {
    return null;
  }
}

export const loadTrending = createServerFn({ method: "GET" })
  .validator((d: { window: string; language: string }) => ({ window: WINDOWS.find((w) => w === d.window) ?? ("week" as Window), language: String(d.language ?? "").slice(0, 64) }))
  .handler(async ({ data }): Promise<TrendingPage> => {
    const [repos, people] = await Promise.all([read<Trending>(trendingPath(data.window, data.language)), read<TrendingPeople>(trendingPeoplePath(data.window))]);
    return { repos, people };
  });
