import { createFileRoute, redirect } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { pageHead } from "@/lib/head";
import { signedInHint } from "@/lib/public-pages";

/**
 * Explore for someone signed out (`/explore`): the repositories gaining stars fastest and who's
 * gaining followers, over today, this week or this month, read before anything renders. The view,
 * the window and the language are in the query (`?window=month&language=Rust`). Someone signed in
 * goes to the same view on their Home, where it's beside their own feed.
 */
export const Route = createFileRoute("/explore")({
  beforeLoad: async ({ search }) => {
    if (!signedInHint()) return;
    const { feedHref, readFeedView } = await import("@/lib/feed-api");
    // Trending is what's here, so it's what they get there.
    throw redirect({ href: feedHref(readFeedView(search, "public"), "home"), statusCode: 307 });
  },
  loaderDeps: ({ search }) => ({ window: search.window ?? "", language: search.language ?? "" }),
  loader: async ({ deps }) => {
    const [{ loadTrending }, { readFeedView }] = await Promise.all([import("@/lib/feed-server"), import("@/lib/feed-api")]);
    const { window, language } = readFeedView(deps, "public");
    return loadTrending({ data: { window, language } });
  },
  head: () => {
    const description = "What's moving on roll: the repositories gaining stars fastest, and the people behind them.";
    return pageHead({ title: "Explore", description, canonical: "https://roll.sh/explore", og: { title: "Explore roll", description, type: "website" } });
  },
  component: Page,
  pendingComponent: ExploreSkeleton,
});

const PublicExplore = lazy(() => import("@/components/feed/public-explore"));

function Page() {
  const data = Route.useLoaderData();
  const search = Route.useSearch() as { tab?: string; window?: string; language?: string };
  return (
    <Suspense fallback={<ExploreSkeleton />}>
      <PublicExplore data={data} search={search} />
    </Suspense>
  );
}

/** The page's shape while trending is read. */
function ExploreSkeleton() {
  return (
    <PublicShell
      crumb={<span className="font-medium">Explore</span>}
      explore={false}
      tabs={
        <div className="flex gap-5 pb-3.5">
          {[70, 52].map((w, i) => (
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
