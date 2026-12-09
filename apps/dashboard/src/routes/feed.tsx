import { createFileRoute } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { pageHead } from "@/lib/head";
import { signedInHint } from "@/lib/public-pages";

/**
 * The feed (`/feed`), for everyone: Trending (the repositories gaining stars fastest) and People
 * (who's gaining followers), over today, this week or this month, and, for someone signed in, For
 * you: what the people they follow did and what's moving in the repos they star. Trending is the
 * same for everyone, so it's read before anything renders (anonymously on the server, as the viewer
 * in a signed-in browser); the personal feed is read in the viewer's browser. The tab, the window
 * and the language are in the query (`?tab=trending&window=month&language=Rust`). How it's ranked
 * is docs/code/feed.md.
 */
export const Route = createFileRoute("/feed")({
  loaderDeps: ({ search }) => ({ window: search.window ?? "", language: search.language ?? "" }),
  loader: async ({ deps }) => {
    const [{ findTrending }, { readFeedView }] = await Promise.all([import("@/lib/feed-data"), import("@/lib/feed-api")]);
    const signedIn = signedInHint();
    const view = readFeedView(deps, signedIn);
    return { ...(await findTrending(view.window, view.language)), signedIn };
  },
  head: () => {
    const title = "Feed";
    const description = "What's moving on roll: the repositories gaining stars fastest, the people behind them, and a feed of your own from who you follow and what you star.";
    return pageHead({ title, description, og: { title: "Trending on roll", description, type: "website" } });
  },
  component: Page,
  pendingComponent: FeedSkeleton,
});

const FeedPage = lazy(() => import("@/components/feed/feed-page"));

function Page() {
  const data = Route.useLoaderData();
  const search = Route.useSearch() as { tab?: string; window?: string; language?: string };
  return (
    <Suspense fallback={<FeedSkeleton />}>
      <FeedPage data={data} search={search} />
    </Suspense>
  );
}

/** The page's shape while trending is read. */
function FeedSkeleton() {
  return (
    <PublicShell
      crumb={<span className="font-medium">Feed</span>}
      feed={false}
      tabs={
        <div className="flex gap-5 pb-3.5">
          {[58, 70, 52].map((w, i) => (
            <div key={i} className="h-4 rounded bg-panel-2/70" style={{ width: w }} />
          ))}
        </div>
      }
    >
      <main className={`${PAGE} py-8 sm:py-10`} aria-hidden>
        <div className="h-7 w-40 rounded bg-panel-2" />
        <div className="mt-8 space-y-8 border-t border-line pt-6">
          {[52, 38, 60, 44].map((w, i) => (
            <div key={i} className="space-y-3">
              <div className="h-5 rounded bg-panel-2" style={{ width: `${w / 2}%` }} />
              <div className="h-3 rounded bg-panel-2/70" style={{ width: `${w}%` }} />
            </div>
          ))}
        </div>
      </main>
    </PublicShell>
  );
}
