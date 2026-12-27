import { TrendingUp, Users, type LucideIcon } from "lucide-react";
import { ACTION_GO } from "@/components/header-actions";
import { Link } from "@/components/link";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { tabLink } from "@/components/tab-link";
import { feedHref, feedTabs, gained, readFeedView, TAB_LABEL, WINDOW_WORDS, type FeedTab } from "@/lib/feed-api";
import type { TrendingPage } from "@/lib/feed-server";
import { PersonRow, RailTitle } from "./shared";
import { MovingRail, TrendingPeopleList, TrendingRepos } from "./trending";

const ICON: Partial<Record<FeedTab, LucideIcon>> = { trending: TrendingUp, people: Users };

/** What signing in adds. */
function MakeItYours() {
  return (
    <section className="rounded-xl border border-line bg-panel p-5">
      <h2 className="text-[14px] font-semibold tracking-[-0.02em]">Make it yours</h2>
      <p className="mt-1.5 text-[13px] leading-relaxed text-muted">Sign in to see what the people you follow are doing and what&apos;s new in the repositories you star.</p>
      <Link href="/signin" className={`${ACTION_GO} mt-4 w-fit`}>
        Sign in
      </Link>
    </section>
  );
}

/** Explore for someone signed out: trending repositories and people, each with the other in short beside it. */
export default function PublicExplore({ data, search }: { data: TrendingPage; search: { tab?: string; window?: string; language?: string } }) {
  const view = readFeedView(search, "public");
  const { repos, people } = data;

  const tabs = (
    <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Explore">
      {feedTabs("public").map((t) => {
        const Icon = ICON[t];
        return (
          <Link key={t} href={feedHref({ ...view, tab: t }, "public")} aria-current={t === view.tab ? "page" : undefined} className={tabLink(t === view.tab)}>
            {Icon && <Icon className="size-4" strokeWidth={1.5} />}
            {TAB_LABEL[t]}
          </Link>
        );
      })}
    </nav>
  );

  return (
    <PublicShell crumb={<span className="font-medium">Explore</span>} tabs={tabs} explore={false}>
      <main className={`${PAGE} py-8 sm:py-10`}>
        <div className="flex items-start gap-12 xl:gap-16">
          <div className="min-w-0 flex-1 lg:max-w-[880px]">
            {view.tab === "people" ? <TrendingPeopleList people={people} view={view} place="public" /> : <TrendingRepos trending={repos} view={view} place="public" />}
          </div>
          <aside className="sticky top-[calc(var(--public-top)+2rem)] w-80 shrink-0 space-y-10 max-lg:hidden">
            <MakeItYours />
            {view.tab === "people" && repos && <MovingRail trending={repos} place="public" />}
            {view.tab === "trending" && people && people.items.length > 0 && (
              <section>
                <RailTitle
                  more={
                    <Link href={feedHref({ ...view, tab: "people" }, "public")} className="text-[12px] text-muted outline-none hover:text-fg focus-visible:text-fg">
                      See all
                    </Link>
                  }
                >
                  People to know
                </RailTitle>
                <div className="space-y-3.5">
                  {people.items.slice(0, 5).map((p) => (
                    <PersonRow key={p.owner.name} owner={p.owner} following={p.viewer_follows}>
                      {p.followers_gained > 0 ? (
                        <>
                          <span className="font-mono text-fg tabular-nums">{gained(p.followers_gained)}</span> {p.followers_gained === 1 ? "follower" : "followers"} {WINDOW_WORDS[view.window]}
                        </>
                      ) : (
                        `${p.landings.toLocaleString("en-US")} landings ${WINDOW_WORDS[view.window]}`
                      )}
                    </PersonRow>
                  ))}
                </div>
              </section>
            )}
          </aside>
        </div>
      </main>
    </PublicShell>
  );
}
