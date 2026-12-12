import { createFileRoute } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { OrgOverview } from "@/components/owner/owner-overview";
import { OwnerSearch, OwnerTabs } from "@/components/owner/owner-tabs";
import { PersonProfile } from "@/components/owner/profile";
import { Portrait } from "@/components/repo/avatar";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { Connecting } from "@/components/loading";
import { canonicalOn } from "@/lib/code-meta";
import { CARD, pageHead } from "@/lib/head";
import { ownerTabs, pickTab, readFilter } from "@/lib/owner-page";
import { readPackagesFilter } from "@/lib/packages-api";
import { canManageOwner, isOwnerMember, useOwnerOrg } from "@/lib/orgs-seam";
import { or404, ownerMoved, ownerOr404 } from "@/lib/public-pages";
import { useReadAgainAsViewer, useViewer } from "@/lib/viewer";

/**
 * A person's or an organisation's page (`/<owner>`), for everyone: who they are and their
 * repositories (a signed-in member sees the private ones too, read in the browser with their
 * session). The tabs are in the header. Overview is the page's face and differs by kind: an
 * organisation's name on a horizon of its landings, a person's profile (components/owner/profile.tsx).
 * Packages (what they've pushed to roll's registry) is a tab for everyone where the registry runs,
 * and Bots (the owner's AI teammates, components/bots/owner-bots.tsx) where they have some.
 * The owner's own people get their tabs in the same page: Projects, an org's People, Settings. The
 * tab and the Repositories filter are in the query (`?tab=repositories&q=…`).
 */
export const Route = createFileRoute("/$owner/")({
  loader: async ({ params, location }) => {
    ownerOr404(params.owner);
    const { findOwner } = await import("@/lib/repo-data");
    const { findOwnerPackages } = await import("@/lib/packages-data");
    const { findOwnerBots } = await import("@/lib/bots-data");
    const [{ owner, landings, profile, now }, packages, bots] = await Promise.all([findOwner(params.owner), findOwnerPackages(params.owner), findOwnerBots(params.owner)]);
    // A renamed org: the API answers its old name with the org under its new one (a 308 here).
    ownerMoved(or404(owner).name, params.owner, location.searchStr);
    return { owner: or404(owner), landings, profile, now, packages, bots };
  },
  head: ({ loaderData, match }) => {
    const o = loaderData?.owner;
    if (!o) return {};
    const title = o.display_name && o.display_name !== o.name ? `${o.display_name} (${o.name})` : o.name;
    const description = o.bio ?? `${o.name} on roll — ${o.repos_count} repositor${o.repos_count === 1 ? "y" : "ies"}.`;
    const url = o.repos[0] ? canonicalOn(o.repos[0].web_url, match.pathname) : undefined;
    // Its card, on the site its repos live at (an owner with no public repo has no such site to name).
    const src = o.repos[0] ? canonicalOn(o.repos[0].web_url, `/opengraph-image/${encodeURIComponent(o.name)}`) : undefined;
    const image = src ? { url: src, ...CARD, alt: title } : undefined;
    return pageHead({ title, description, canonical: url, og: { title, description, url, type: "profile", image } });
  },
  component: OwnerPage,
  pendingComponent: OwnerSkeleton,
});

const OwnerRepositories = lazy(() => import("@/components/owner/repositories-tab").then((m) => ({ default: m.OwnerRepositories })));
const OwnerProjects = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerProjects })));
const OwnerPeople = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerPeople })));
const OwnerPackagesTab = lazy(() => import("@/components/owner/owner-packages").then((m) => ({ default: m.OwnerPackagesTab })));
const OwnerBotsTab = lazy(() => import("@/components/bots/owner-bots").then((m) => ({ default: m.OwnerBotsTab })));
const OwnerSettings = lazy(() => import("@/components/owner/owner-member").then((m) => ({ default: m.OwnerSettings })));

function OwnerPage() {
  const { owner: o, landings, profile, now, packages, bots } = Route.useLoaderData();
  const search = Route.useSearch();
  const viewer = useViewer();
  // Read on the server as nobody: a member's private repositories come with a second read, as them.
  useReadAgainAsViewer();
  const info = viewer.status === "signed_in" ? viewer.info : null;
  const org = useOwnerOrg(o, viewer.status === "signed_in" ? viewer : null);
  const tabs = ownerTabs(o, { member: isOwnerMember(info, o, org), manager: canManageOwner(info, o, org) }, packages !== null, bots?.length ?? null);
  // A tab the viewer may get once the browser knows them: keep it asked for rather than flashing Overview.
  const asked = search.tab;
  const waiting =
    !!asked && !tabs.includes(asked as never) && (viewer.status === "checking" || (viewer.status === "signed_in" && (!info || org === undefined)));
  const tab = pickTab(asked, tabs);
  const loading = <Connecting shape="lines" rows={3} label="Loading…" />;
  return (
    <PublicShell
      crumb={
        <span className="flex min-w-0 items-center gap-2">
          <Portrait name={o.name} size={22} org={o.kind === "org"} />
          <span className="truncate font-medium">{o.name}</span>
        </span>
      }
      search={o.repos.length > 0 && <OwnerSearch owner={o.name} q={tab === "repositories" ? readFilter(search).q : ""} />}
      tabs={<OwnerTabs owner={o.name} tabs={tabs} tab={tab} repos={o.repos.length} stars={profile?.stars} packages={packages?.packages} bots={bots?.length} />}
    >
      {waiting ? (
        <main className={`${PAGE} py-8`}>{loading}</main>
      ) : o.kind === "user" && (tab === "overview" || tab === "repositories" || tab === "stars") ? (
        <PersonProfile owner={o} profile={profile} now={now} tab={tab} filter={readFilter(search)} />
      ) : tab === "overview" ? (
        <OrgOverview owner={o} profile={profile} landings={landings} now={now} member={isOwnerMember(info, o, org)} manager={canManageOwner(info, o, org)} />
      ) : (
        <main className={`${PAGE} py-8`}>
          {tab === "repositories" ? (
            <Suspense fallback={loading}>
              <OwnerRepositories owner={o.name} repos={o.repos} filter={readFilter(search)} now={now} />
            </Suspense>
          ) : tab === "bots" && bots ? (
            <Suspense fallback={loading}>
              <OwnerBotsTab owner={o.name} bots={bots} manager={canManageOwner(info, o, org)} />
            </Suspense>
          ) : tab === "packages" && packages ? (
            <Suspense fallback={loading}>
              <OwnerPackagesTab owner={o.name} summary={packages} filter={readPackagesFilter(search)} member={isOwnerMember(info, o, org)} />
            </Suspense>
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
            loading
          )}
        </main>
      )}
    </PublicShell>
  );
}

/** The page's shape while it loads: the header's rows, then a name and a few lines. */
function OwnerSkeleton() {
  return (
    <PublicShell
      crumb={<span className="h-4 w-28 rounded bg-panel-2" />}
      tabs={
        <div className="flex gap-5 pb-3.5">
          {[76, 104].map((w, i) => (
            <div key={i} className="h-4 rounded bg-panel-2/70" style={{ width: w }} />
          ))}
        </div>
      }
    >
      <main className={`${PAGE} py-12 sm:py-16`}>
        <span className="block size-[52px] rounded-[24%] border border-line bg-panel-2" />
        <div className="mt-7 h-12 w-72 max-w-full rounded-lg bg-panel-2" />
        <div className="mt-5 h-4 w-96 max-w-full rounded bg-panel" />
        <p className="mt-10 text-[13px] text-subtle">
          <span className="shimmer">Loading…</span>
        </p>
      </main>
    </PublicShell>
  );
}
