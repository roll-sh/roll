import { createFileRoute } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { OwnerHero } from "@/components/owner/owner-hero";
import { OwnerOverview, OwnerRepositories } from "@/components/owner/owner-repos";
import { Monogram } from "@/components/repo/avatar";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { Connecting } from "@/components/loading";
import { canonicalOn } from "@/lib/code-meta";
import { pageHead } from "@/lib/head";
import { ownerTabs, pickTab, readFilter } from "@/lib/owner-page";
import { canManageOwner, isOwnerMember, useOwnerOrg } from "@/lib/orgs-seam";
import { or404, ownerMoved, ownerOr404 } from "@/lib/public-pages";
import { useReadAgainAsViewer, useViewer } from "@/lib/viewer";

/**
 * A person's or an organisation's page (`/<owner>`), for everyone: who they are and their
 * repositories (a signed-in member sees the private ones too, read in the browser with their
 * session). The owner's own people get their tabs in the same page: Projects, an org's People,
 * Settings. The tab and the Repositories filter are in the query (`?tab=repositories&q=…`).
 */
export const Route = createFileRoute("/$owner/")({
  loader: async ({ params, location }) => {
    ownerOr404(params.owner);
    const { findOwner } = await import("@/lib/repo-data");
    const { owner, now } = await findOwner(params.owner);
    // A renamed org: the API answers its old name with the org under its new one (a 308 here).
    ownerMoved(or404(owner).name, params.owner, location.searchStr);
    return { owner: or404(owner), now };
  },
  head: ({ loaderData, match }) => {
    const o = loaderData?.owner;
    if (!o) return {};
    const title = o.display_name && o.display_name !== o.name ? `${o.display_name} (${o.name})` : o.name;
    const description = o.bio ?? `${o.name} on roll — ${o.repos_count} repositor${o.repos_count === 1 ? "y" : "ies"}.`;
    const url = o.repos[0] ? canonicalOn(o.repos[0].web_url, match.pathname) : undefined;
    return pageHead({ title, description, canonical: url, og: { title, description, url, type: "profile" } });
  },
  component: OwnerPage,
  pendingComponent: OwnerSkeleton,
});

const OwnerProjects = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerProjects })));
const OwnerPeople = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerPeople })));
const OwnerSettings = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerSettings })));

function OwnerPage() {
  const { owner: o, now } = Route.useLoaderData();
  const search = Route.useSearch();
  const viewer = useViewer();
  // Read on the server as nobody: a member's private repositories come with a second read, as them.
  useReadAgainAsViewer();
  const info = viewer.status === "signed_in" ? viewer.info : null;
  const org = useOwnerOrg(o, viewer.status === "signed_in" ? viewer : null);
  const tabs = ownerTabs(o, { member: isOwnerMember(info, o, org), manager: canManageOwner(info, o, org) });
  // A tab the viewer may get once the browser knows them: keep it asked for rather than flashing Overview.
  const asked = search.tab;
  const waiting =
    !!asked && !tabs.includes(asked as never) && (viewer.status === "checking" || (viewer.status === "signed_in" && (!info || org === undefined)));
  const tab = pickTab(asked, tabs);
  const merges = o.repos.reduce((s, r) => s + r.stats.merges_today, 0);
  const loading = <Connecting shape="lines" rows={3} label="Loading…" />;
  return (
    <PublicShell
      crumb={
        <span className="flex min-w-0 items-center gap-2">
          <Monogram name={o.name} size={22} org={o.kind === "org"} />
          <span className="truncate font-medium">{o.name}</span>
        </span>
      }
    >
      <OwnerHero owner={o} repos={o.repos.length} merges={merges} tabs={tabs} tab={tab} />
      <main className={`${PAGE} py-8`}>
        {waiting ? (
          loading
        ) : tab === "repositories" ? (
          <OwnerRepositories owner={o.name} repos={o.repos} filter={readFilter(search)} now={now} />
        ) : tab === "projects" ? (
          <Suspense fallback={loading}>
            <OwnerProjects owner={o.name} org={org ?? null} />
          </Suspense>
        ) : tab === "people" && org ? (
          <Suspense fallback={loading}>
            <OwnerPeople org={org} />
          </Suspense>
        ) : tab === "settings" && info ? (
          <Suspense fallback={loading}>
            <OwnerSettings owner={o} repos={o.repos} info={info} org={org ?? null} />
          </Suspense>
        ) : (
          <OwnerOverview owner={o.name} repos={o.repos} now={now} />
        )}
      </main>
    </PublicShell>
  );
}

/** The page's shape while it loads: the hero's avatar and name, then the cards. */
function OwnerSkeleton() {
  return (
    <PublicShell>
      <section className="border-b border-line">
        <div className={`${PAGE} pt-10 pb-14 sm:pt-14`}>
          <div className="flex items-end gap-6">
            <span className="size-[72px] shrink-0 rounded-full border border-line bg-panel-2 sm:size-24" />
            <div className="min-w-0 flex-1 space-y-3">
              <div className="h-8 w-56 max-w-full rounded-md bg-panel-2" />
              <div className="h-4 w-32 rounded bg-panel" />
            </div>
          </div>
          <p className="mt-8 text-[13px] text-subtle">
            <span className="shimmer">Loading…</span>
          </p>
        </div>
      </section>
      <main className={`${PAGE} py-8`}>
        <div className="grid gap-3 sm:grid-cols-2 lg:w-[calc(100%-22.5rem)]">
          {[0, 1, 2, 3].map((i) => (
            <div key={i} className="h-36 rounded-xl border border-line bg-panel" />
          ))}
        </div>
      </main>
    </PublicShell>
  );
}
