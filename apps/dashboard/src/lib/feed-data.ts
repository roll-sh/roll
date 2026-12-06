/**
 * Where the `/feed` page's trending lists come from, as `repo-data.ts` does it for repos: the
 * server reads anonymously (`feed-server.ts`); a signed-in viewer's browser asks as them, so the
 * rows know what they starred and who they follow. Loaders `await import()` this module.
 */

import { viewerFeed, type Window } from "./feed-api";
import type { TrendingPage } from "./feed-server";
import { asSomeone } from "./repo-data";

export async function findTrending(window: Window, language: string): Promise<TrendingPage> {
  if (asSomeone()) {
    try {
      const [repos, people] = await Promise.all([viewerFeed.trending(window, language), viewerFeed.people(window)]);
      return { repos, people, now: Math.floor(Date.now() / 1000) };
    } catch {
      // A session that ended, or an API that can't be reached from here: ask as the world does.
    }
  }
  const { loadTrending } = await import("./feed-server");
  return loadTrending({ data: { window, language } });
}
