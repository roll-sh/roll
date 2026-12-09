import { createFileRoute } from "@tanstack/react-router";
import { PackageCrumb, PackagePage, PackageTabs, packageTabs, type PackageTab } from "@/components/packages/package-page";
import { PAGE, PublicShell } from "@/components/repo/public-header";
import { pageHead } from "@/lib/head";
import { ownerOr404 } from "@/lib/public-pages";
import { useReadAgainAsViewer } from "@/lib/viewer";

/**
 * A package's page (`/packages/<owner>/<name>`; the splat is the name, its slashes kept), for
 * everyone: what it is, how to pull it, and its versions. It's looked up before anything renders,
 * as the viewer: anonymously on the server (public packages), and with their session in a
 * signed-in browser, so a private package they can read is here and a 404 for everyone else. A
 * renamed owner is a 308. `/packages/<owner>` alone is the owner's Packages tab.
 */
export const Route = createFileRoute("/packages/$owner/$")({
  loader: async ({ params: { owner, _splat: name = "" }, location }) => {
    ownerOr404(owner);
    const { findPackage, ownerPackagesTab } = await import("@/lib/packages-data");
    if (!name) throw ownerPackagesTab(owner);
    return findPackage(owner, name, location.searchStr);
  },
  head: ({ loaderData }) => {
    const p = loaderData?.pkg;
    if (!p) return {};
    const title = `${p.full_name} · Packages`;
    const description = p.description ?? `${p.full_name} on roll: pull it with ${p.pull_command}.`;
    return pageHead({ title, description, og: { title, description, type: "website" } });
  },
  component: Page,
  pendingComponent: PackageSkeleton,
});

function Page() {
  const { pkg, org, versions, now } = Route.useLoaderData();
  const search = Route.useSearch() as { tab?: string };
  // Read on the server as nobody: what the viewer may do here comes with a second read, as them.
  useReadAgainAsViewer();
  const tabs = packageTabs(pkg);
  const tab: PackageTab = tabs.find((t) => t === search.tab) ?? "overview";
  return (
    <PublicShell crumb={<PackageCrumb pkg={pkg} org={org} />} tabs={<PackageTabs pkg={pkg} tabs={tabs} tab={tab} />}>
      <PackagePage pkg={pkg} versions={versions} now={now} tab={tab} />
    </PublicShell>
  );
}

/** The page's shape while the package is looked up. */
function PackageSkeleton() {
  return (
    <PublicShell
      crumb={<span className="h-4 w-40 rounded bg-panel-2" />}
      tabs={
        <div className="flex gap-5 pb-3.5">
          {[76, 84].map((w, i) => (
            <div key={i} className="h-4 rounded bg-panel-2/70" style={{ width: w }} />
          ))}
        </div>
      }
    >
      <main className={`${PAGE} py-8 sm:py-10`}>
        <div className="flex items-start gap-4">
          <span className="block size-11 rounded-xl border border-line bg-panel-2" />
          <div>
            <div className="h-7 w-56 max-w-full rounded-lg bg-panel-2" />
            <div className="mt-2.5 h-4 w-72 max-w-full rounded bg-panel" />
          </div>
        </div>
        <div className="mt-8 h-28 max-w-[52rem] rounded-xl border border-line bg-panel" />
      </main>
    </PublicShell>
  );
}
