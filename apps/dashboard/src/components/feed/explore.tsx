import { useNavigate, useSearch } from "@tanstack/react-router";
import { Rss, TrendingUp, Users, type LucideIcon } from "lucide-react";
import { useEffect, useRef } from "react";
import { AppShell } from "@/components/app-shell";
import { useNow } from "@/components/code/shared";
import { Link } from "@/components/link";
import { HomeCrumb } from "@/components/workspace/home-bar";
import { appHref } from "@/lib/app-path";
import { feedHref, feedTabs, readFeedView, TAB_LABEL, trendingPath, trendingPeoplePath, type FeedTab, type FeedView, type Trending, type TrendingPeople } from "@/lib/feed-api";
import { useKnown } from "@/lib/known";
import { useFollowScope, useOrgs } from "@/lib/org-scope";
import { ForYou, SuggestedPeople } from "./for-you";
import { pill } from "./shared";
import { FeedSkeleton, MovingRail, TrendingPeopleList, TrendingRepos, WindowPicker } from "./trending";

const ICON: Record<FeedTab, LucideIcon> = { "for-you": Rss, trending: TrendingUp, people: Users };

/** It's the person's own: opened from an org it shows their own Home, and picking an org from here goes to that org's. */
function useOwnHome() {
  useFollowScope("me");
  const { scope } = useOrgs();
  const navigate = useNavigate();
  const before = useRef(scope);
  useEffect(() => {
    if (before.current === "personal" && scope !== "personal") void navigate({ href: appHref() });
    before.current = scope;
  }, [scope, navigate]);
}

function Views({ view }: { view: FeedView }) {
  return (
    <nav aria-label="Explore" className="-ml-1 flex gap-1">
      {feedTabs("home").map((t) => {
        const Icon = ICON[t];
        return (
          <Link key={t} href={feedHref({ ...view, tab: t }, "home")} aria-current={t === view.tab ? "page" : undefined} className={pill(t === view.tab)}>
            <Icon className="size-3.5" strokeWidth={1.5} />
            {TAB_LABEL[t]}
          </Link>
        );
      })}
    </nav>
  );
}

/**
 * Explore, on a person's own Home: their feed, trending repositories or trending people in the main
 * column, and beside it, in short, what the other two hold. What was read last time shows at once
 * and is read again behind it.
 */
export function Explore() {
  useOwnHome();
  const view = readFeedView(useSearch({ strict: false }) as Record<string, unknown>, "home");
  const now = useNow(60_000);
  const listed = view.tab === "trending";
  // Beside the feed and the people it's the week, every language: the view's own only where it's the page.
  const trending = useKnown<Trending>(trendingPath(listed ? view.window : "week", listed ? view.language : ""), { person: true });
  const people = useKnown<TrendingPeople>(view.tab === "people" ? trendingPeoplePath(view.window) : null, { person: true });

  return (
    <AppShell wide crumb={<HomeCrumb />} crumbOnPhone>
      <h1 className="sr-only">Explore</h1>
      <div className="@container">
        <div className="grid gap-x-14 @4xl:grid-cols-[minmax(0,880px)_minmax(0,320px)] @4xl:justify-between">
          <div className="min-w-0">
            <div className="mb-5 flex flex-wrap items-center justify-between gap-x-6 gap-y-2">
              <Views view={view} />
              {view.tab !== "for-you" && <WindowPicker view={view} place="home" />}
            </div>
            {view.tab === "for-you" && <ForYou now={now} />}
            {listed && (trending.value || trending.error ? <TrendingRepos trending={trending.value ?? null} view={view} place="home" /> : <FeedSkeleton label="Loading what's trending…" />)}
            {view.tab === "people" && (
              <>
                {/* Beside the list where there's room; above it where there isn't. */}
                <div className="mb-9 empty:hidden @4xl:hidden">
                  <SuggestedPeople />
                </div>
                {people.value || people.error ? <TrendingPeopleList people={people.value ?? null} view={view} place="home" /> : <FeedSkeleton label="Loading who's trending…" />}
              </>
            )}
          </div>
          <aside className="sticky top-16 space-y-10 self-start pt-1 @max-4xl:hidden">
            {!listed && trending.value && <MovingRail trending={trending.value} place="home" />}
            <SuggestedPeople />
          </aside>
        </div>
      </div>
    </AppShell>
  );
}
