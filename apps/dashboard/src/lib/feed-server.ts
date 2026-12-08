/**
 * Trending for the public `/feed` page, read on the server: anonymously, which is all trending is
 * (public repos, one list for everyone). A signed-in viewer's browser reads it again as them
 * (`feed-data.ts`), for what they starred and who they follow.
 */

import { createServerFn } from "@tanstack/react-start";
import { trendingPath, trendingPeoplePath, WINDOWS, type Trending, type TrendingPeople, type Window } from "./feed-api";
import { serverApi } from "./roll-api";

export interface TrendingPage {
  /** Null where this roll has no feed (an older daemon, or roll code is off). */
  repos: Trending | null;
  people: TrendingPeople | null;
  /** Unix seconds, so the server and the browser say the same "3h ago". */
  now: number;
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
    return { repos, people, now: Math.floor(Date.now() / 1000) };
  });
