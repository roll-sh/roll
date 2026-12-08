import { Rss, TrendingUp, Users, type LucideIcon } from "lucide-react";
import { ACTION_GO } from "@/components/header-actions";
import { Link } from "@/components/link";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { tabLink } from "@/components/tab-link";
import { feedHref, feedTabs, gained, readFeedView, TAB_LABEL, WINDOW_LABEL, WINDOW_WORDS, type FeedTab, type FeedView } from "@/lib/feed-api";
import type { TrendingPage } from "@/lib/feed-server";
import { useReadAgainAsViewer, useViewer } from "@/lib/viewer";
import { ForYou, SuggestedPeople } from "./for-you";
import { PersonRow, RailTitle } from "./shared";
import { TrendingPeopleList, TrendingRepos, TrendingShort } from "./trending";

const ICON: Record<FeedTab, LucideIcon> = { "for-you": Rss, trending: TrendingUp, people: Users };

const MORE = "text-[12px] text-muted outline-none hover:text-fg focus-visible:text-fg";

/** For someone signed out: what signing in adds. */
function MakeItYours() {
  return (
    <section className="rounded-xl border border-line bg-panel p-5">
      <h2 className="text-[14px] font-semibold tracking-[-0.02em]">Make it yours</h2>
      <p className="mt-1.5 text-[13px] leading-relaxed text-muted">Sign in and the feed follows the people you follow and the repositories you star.</p>
      <Link href="/signin" className={`${ACTION_GO} mt-4 w-fit`}>
        Sign in
      </Link>
    </section>
  );
}

/**
 * The feed page: the tabs in the header (For you only for someone signed in), the tab's list in
 * the main column, and beside it what the other tabs hold in short, so each one leads to the rest.
 */
export default function FeedPage({ data, search }: { data: TrendingPage & { signedIn: boolean }; search: { tab?: string; window?: string; language?: string } }) {
  const viewer = useViewer();
  // Trending is read on the server as nobody: what the viewer starred and follows comes with a second read.
  useReadAgainAsViewer();
  // The hint decided what the server rendered; the API's answer about who's here replaces it.
  const signedIn = viewer.status === "checking" ? data.signedIn : viewer.status === "signed_in";
  const view: FeedView = readFeedView(search, signedIn);
  const { repos, people, now } = data;

  const tabs = (
    <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Feed">
      {feedTabs(signedIn).map((t) => {
        const Icon = ICON[t];
        return (
          <Link key={t} href={feedHref({ ...view, tab: t }, signedIn)} aria-current={t === view.tab ? "page" : undefined} className={tabLink(t === view.tab)}>
            <Icon className="size-4" />
            {TAB_LABEL[t]}
          </Link>
        );
      })}
    </nav>
  );

  const trendingRail = repos && repos.items.length > 0 && (
    <section>
      <RailTitle
        more={
          <Link href={feedHref({ ...view, tab: "trending" }, signedIn)} className={MORE}>
            See all
          </Link>
        }
      >
        Trending {WINDOW_LABEL[view.window].toLowerCase()}
      </RailTitle>
      <TrendingShort trending={repos} view={view} />
    </section>
  );
  const peopleRail = people && people.items.length > 0 && (
    <section>
      <RailTitle
        more={
          <Link href={feedHref({ ...view, tab: "people" }, signedIn)} className={MORE}>
            See all
          </Link>
        }
      >
        People to know
      </RailTitle>
      <div className="space-y-3.5">
        {people.items.slice(0, 5).map((p) => (
          <PersonRow key={p.owner.name} owner={p.owner} following={p.viewer_follows}>
            <span className="font-mono text-fg tabular-nums">{gained(p.followers_gained)}</span> followers {WINDOW_WORDS[view.window]}
          </PersonRow>
        ))}
      </div>
    </section>
  );

  return (
    <PublicShell crumb={<span className="font-medium">Feed</span>} tabs={tabs} feed={false}>
      <main className={`${PAGE} py-8 sm:py-10`}>
        <div className="flex items-start gap-12 xl:gap-16">
          <div className="min-w-0 flex-1 lg:max-w-[880px]">
            {view.tab === "for-you" && <ForYou now={now} />}
            {view.tab === "trending" && <TrendingRepos trending={repos} view={view} signedIn={signedIn} />}
            {view.tab === "people" && <TrendingPeopleList people={people} view={view} signedIn={signedIn} />}
          </div>
          <aside className="sticky top-[calc(var(--public-top)+2rem)] w-80 shrink-0 space-y-10 max-lg:hidden">
            {!signedIn && <MakeItYours />}
            {view.tab !== "trending" && trendingRail}
            {view.tab === "for-you" && <SuggestedPeople />}
            {view.tab === "trending" && peopleRail}
            {view.tab === "people" && signedIn && <SuggestedPeople />}
          </aside>
        </div>
      </main>
    </PublicShell>
  );
}
