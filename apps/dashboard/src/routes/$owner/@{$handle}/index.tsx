import { createFileRoute } from "@tanstack/react-router";
import { Activity, Info } from "lucide-react";
import { LiveBotAvatar } from "@/components/bots/live-avatar";
import { BotChip } from "@/components/bots/bot-chip";
import { BotProfile, type BotTab } from "@/components/bots/bot-profile";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { tabLink } from "@/components/tab-link";
import { pageHead } from "@/lib/head";
import { ownerOr404 } from "@/lib/public-pages";

/**
 * A bot's profile (`/{owner}/@{handle}`, docs/code/bots.md §10.2.2): read on the server as nobody
 * (a public bot renders for everyone), again in the browser as a signed-in viewer (a members-only
 * bot is theirs to see and a 404 to everyone else). The `@` keeps it apart from a repo: the router
 * ranks a fixed prefix above a bare parameter, and both are index routes so the prefix decides (`router.test.tsx`).
 */
export const Route = createFileRoute("/$owner/@{$handle}/")({
  loader: async ({ params, location }) => {
    ownerOr404(params.owner);
    const { findBot } = await import("@/lib/bots-data");
    return findBot(params.owner, params.handle, location.searchStr);
  },
  head: ({ loaderData }) => {
    const b = loaderData?.bot;
    if (!b) return {};
    const title = `${b.display_name} (@${b.owner}/${b.handle})`;
    const description = b.role || `A bot of ${b.owner}'s on roll, made by ${b.made_by}.`;
    return pageHead({ title, description, og: { title, description, type: "profile" } });
  },
  component: BotPage,
  pendingComponent: BotSkeleton,
});

const TABS: { key: BotTab; label: string; icon: typeof Activity }[] = [
  { key: "activity", label: "Activity", icon: Activity },
  { key: "about", label: "About", icon: Info },
];

function BotPage() {
  const page = Route.useLoaderData();
  const search: { tab?: string } = Route.useSearch();
  const tab: BotTab = search.tab === "about" ? "about" : "activity";
  const { bot: b, org } = page;
  const base = `/${encodeURIComponent(b.owner)}/@${encodeURIComponent(b.handle)}`;
  return (
    <PublicShell
      crumb={
        <span className="flex min-w-0 items-center gap-2">
          <Link href={`/${encodeURIComponent(b.owner)}?tab=bots`} className="flex min-w-0 items-center gap-2 text-muted transition-colors hover:text-fg max-sm:hidden">
            <Portrait name={b.owner} size={22} org={org} />
            <span className="truncate">{b.owner}</span>
          </Link>
          <span aria-hidden className="text-line-2 max-sm:hidden">
            /
          </span>
          <LiveBotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={22} />
          <span className="truncate font-medium">@{b.handle}</span>
          <BotChip />
        </span>
      }
      tabs={
        <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Bot">
          {TABS.map(({ key, label, icon: Icon }) => (
            <Link key={key} href={key === "activity" ? base : `${base}?tab=${key}`} aria-current={key === tab ? "page" : undefined} className={tabLink(key === tab)}>
              <Icon className="size-4" />
              {label}
            </Link>
          ))}
        </nav>
      }
    >
      <BotProfile page={page} tab={tab} />
    </PublicShell>
  );
}

/** The page's shape while it loads: the header, a hexagon's place and a few lines. */
function BotSkeleton() {
  return (
    <PublicShell crumb={<span className="h-4 w-32 rounded bg-panel-2" />}>
      <main className={`${PAGE} py-8 lg:py-10`}>
        <div className="grid gap-x-14 gap-y-10 lg:grid-cols-[18rem_minmax(0,1fr)]">
          <div>
            <span className="block size-24 rounded-[22%] bg-panel-2 lg:size-64" />
            <div className="mt-6 h-7 w-44 rounded-lg bg-panel-2" />
            <div className="mt-3 h-4 w-32 rounded bg-panel" />
          </div>
          <div>
            <div className="h-[76px] rounded-xl border border-line bg-panel" />
            <p className="mt-8 text-[13px] text-subtle">
              <span className="shimmer">Loading…</span>
            </p>
          </div>
        </div>
      </main>
    </PublicShell>
  );
}
