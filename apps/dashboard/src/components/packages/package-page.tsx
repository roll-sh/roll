import { ArrowRight, BookMarked, Download, LayoutGrid, Layers, Settings, type LucideIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useState, type ReactNode } from "react";
import { VisibilityBadge } from "@/components/code/shared";
import { Link } from "@/components/link";
import { tabLink } from "@/components/tab-link";
import { Portrait } from "@/components/repo/avatar";
import { Sparkline } from "@/components/repo/meta";
import { PAGE } from "@/components/repo/public-header";
import { Connecting } from "@/components/loading";
import { KIND_LABEL, packageHref, packagesApi, platformName, realPlatforms, type Package, type Version } from "@/lib/packages-api";
import { formatCount } from "@/lib/format-count";
import { formatBytes } from "@/lib/roll-api";
import { agoMs, formatDate } from "@/lib/time";
import { Command, DigestChip, KindIcon, TagChip } from "./shared";

export type PackageTab = "overview" | "versions" | "settings";

const TAB: Record<PackageTab, { label: string; icon: LucideIcon }> = {
  overview: { label: "Overview", icon: LayoutGrid },
  versions: { label: "Versions", icon: Layers },
  settings: { label: "Settings", icon: Settings },
};

/** The tabs this viewer gets: Settings is the package's managers'. */
export const packageTabs = (pkg: Pick<Package, "viewer">): PackageTab[] => (pkg.viewer.can_manage ? ["overview", "versions", "settings"] : ["overview", "versions"]);

/** A package's crumbs in the header: its owner (their Packages tab), then its name. */
export function PackageCrumb({ pkg, org }: { pkg: Package; org: boolean }) {
  return (
    <>
      <Link href={`/${pkg.owner}?tab=packages`} aria-label={`${pkg.owner}'s packages`} className="flex min-w-0 items-center gap-2 text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:text-fg">
        <Portrait name={pkg.owner} size={22} org={org} />
        <span className="truncate max-sm:hidden">{pkg.owner}</span>
      </Link>
      <span aria-hidden className="text-line-2">
        /
      </span>
      <span className="truncate font-medium">{pkg.name}</span>
    </>
  );
}

/** The package page's tabs, in the header's second row. */
export function PackageTabs({ pkg, tabs, tab }: { pkg: Package; tabs: PackageTab[]; tab: PackageTab }) {
  const href = packageHref(pkg.owner, pkg.name);
  return (
    <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Package">
      {tabs.map((t) => {
        const { label, icon: Icon } = TAB[t];
        const active = t === tab;
        return (
          <Link
            key={t}
            href={t === "overview" ? href : `${href}?tab=${t}`}
            aria-current={active ? "page" : undefined}
            className={tabLink(active)}
          >
            <Icon className="size-4" />
            {label}
            {t === "versions" && pkg.versions > 0 && <span className="rounded-full bg-panel-2 px-1.5 font-mono text-[10.5px] text-muted tabular-nums">{pkg.versions}</span>}
          </Link>
        );
      })}
    </nav>
  );
}

const PackageVersions = lazy(() => import("./package-versions").then((m) => ({ default: m.PackageVersions })));
const PackageSettings = lazy(() => import("./package-settings").then((m) => ({ default: m.PackageSettings })));

/**
 * A package's page (`/packages/<owner>/<name>`): what it is and how to pull it, its versions, and
 * for its managers its settings. Everyone reads a public package; a private one is here only for
 * those who can read it.
 */
export function PackagePage({ pkg, versions, now, tab }: { pkg: Package; versions: Version[]; now: number; tab: PackageTab }) {
  return (
    <main className={`${PAGE} py-8 sm:py-10`}>
      <header className="flex items-start gap-4">
        <span className="flex size-11 shrink-0 items-center justify-center rounded-xl border border-line bg-panel text-muted" title={KIND_LABEL[pkg.kind]}>
          <KindIcon kind={pkg.kind} className="size-5" />
        </span>
        <div className="min-w-0">
          <h1 className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5 text-[26px] leading-tight font-semibold tracking-[-0.04em]">
            <span className="min-w-0 break-words">{pkg.name}</span>
            <VisibilityBadge visibility={pkg.visibility} />
          </h1>
          <p className="mt-1 text-[13px] text-muted">
            {KIND_LABEL[pkg.kind]} · <span className="font-mono text-[12.5px]">{pkg.image}</span>
          </p>
        </div>
      </header>

      <div className="mt-8">
        {tab === "overview" ? (
          <Overview pkg={pkg} versions={versions} now={now} />
        ) : (
          <Suspense fallback={<Connecting shape="lines" rows={4} label="Loading…" />}>
            {tab === "versions" ? <PackageVersions pkg={pkg} now={now} /> : <PackageSettings pkg={pkg} />}
          </Suspense>
        )}
      </div>
    </main>
  );
}

const h2 = "text-[13px] font-semibold tracking-[-0.01em]";

function Overview({ pkg, versions, now }: { pkg: Package; versions: Version[]; now: number }) {
  const href = packageHref(pkg.owner, pkg.name);
  const latest = versions.find((v) => v.digest === pkg.latest?.digest) ?? versions[0];
  const platforms = realPlatforms(pkg.platforms);
  const source = latest?.annotations["org.opencontainers.image.source"];
  const licenses = latest?.annotations["org.opencontainers.image.licenses"];
  const revision = latest?.annotations["org.opencontainers.image.revision"];
  return (
    <div className="grid gap-x-14 gap-y-10 lg:grid-cols-[minmax(0,1fr)_300px]">
      <div className="min-w-0 space-y-10">
        <section className="rounded-xl border border-line bg-panel p-5 sm:p-6">
          <h2 className={h2}>{pkg.latest ? "Pull the latest version" : "Nothing to pull yet"}</h2>
          {pkg.latest ? (
            <>
              <div className="mt-3">
                <Command command={pkg.pull_command} label="Copy the pull command" />
              </div>
              <p className="mt-3 flex flex-wrap items-center gap-x-2 gap-y-1 text-[12.5px] text-muted">
                <TagChip tag={pkg.latest.tag} />
                <span>is</span>
                <DigestChip digest={pkg.latest.digest} marked />
                <span>· pushed {agoMs(pkg.latest.pushed_at, now)}</span>
                {latest && <span>by {latest.pushed_by.name}</span>}
              </p>
            </>
          ) : (
            <p className="mt-2 max-w-[60ch] text-[13.5px] leading-relaxed text-muted">
              No version has a tag. Push one with <span className="font-mono text-fg">docker push {pkg.image}:&lt;tag&gt;</span>, or pull a version by its digest from Versions.
            </p>
          )}
        </section>

        <section>
          <div className="flex items-baseline justify-between gap-4">
            <h2 className="text-[15px] font-semibold tracking-[-0.02em]">Recent tags</h2>
            {pkg.versions > 0 && (
              <Link href={`${href}?tab=versions`} className="flex items-center gap-1 text-[13px] text-accent hover:underline">
                All {pkg.versions} version{pkg.versions === 1 ? "" : "s"} <ArrowRight className="size-3.5" />
              </Link>
            )}
          </div>
          {versions.length === 0 ? (
            <p className="mt-4 rounded-xl border border-dashed border-line px-6 py-10 text-center text-[13px] text-subtle">No tagged versions.</p>
          ) : (
            <ul className="mt-4 border-t border-line">
              {versions.map((v) => (
                <li key={v.digest} className="flex flex-wrap items-center gap-x-5 gap-y-2 border-b border-line py-3.5">
                  <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                    {v.tags.slice(0, 4).map((t) => (
                      <TagChip key={t} tag={t} latest={t === pkg.latest?.tag} />
                    ))}
                    {v.tags.length > 4 && <span className="text-[12px] text-subtle">+{v.tags.length - 4}</span>}
                  </div>
                  <p className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-1 text-[12.5px] text-muted">
                    <DigestChip digest={v.digest} />
                    <span className="font-mono tabular-nums sm:w-[4.5rem] sm:text-right">{formatBytes(v.size_bytes)}</span>
                    <span className="sm:w-20 sm:text-right">{agoMs(v.pushed_at, now)}</span>
                  </p>
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>

      <aside className="min-w-0 space-y-9 text-[13px]">
        <section>
          <h2 className={h2}>About</h2>
          <p className={`mt-2.5 leading-relaxed text-pretty ${pkg.description ? "text-muted" : "text-subtle"}`}>{pkg.description ?? "No description."}</p>
          {pkg.repo && (
            <p className="mt-3">
              <Link href={`/${pkg.repo.full_name}`} className="inline-flex max-w-full items-center gap-1.5 text-accent hover:underline">
                <BookMarked className="size-3.5 shrink-0" />
                <span className="truncate">{pkg.repo.full_name}</span>
              </Link>
              {pkg.follows_repo && <span className="mt-1 block text-[12px] text-subtle">Read by whoever reads the repository.</span>}
            </p>
          )}
        </section>

        <Pulls pkg={pkg} />

        <section>
          <h2 className={`${h2} mb-3`}>Details</h2>
          <dl className="space-y-2">
            <Fact label="Size">{formatBytes(pkg.size_bytes)}</Fact>
            <Fact label="Versions">{pkg.versions.toLocaleString("en-US")}</Fact>
            <Fact label="Tags">{pkg.tags.toLocaleString("en-US")}</Fact>
            {licenses && <Fact label="License">{licenses}</Fact>}
            {revision && <Fact label="Built from">{revision.slice(0, 12)}</Fact>}
            <Fact label="First push">{formatDate(pkg.created_at / 1000)}</Fact>
            <Fact label="Last push">{agoMs(pkg.updated_at, now)}</Fact>
          </dl>
          {source && /^https?:\/\//.test(source) && (
            <p className="mt-3">
              <a href={source} rel="noreferrer nofollow" className="break-all text-accent hover:underline">
                {source.replace(/^https?:\/\//, "")}
              </a>
            </p>
          )}
        </section>

        {platforms.length > 0 && (
          <section>
            <h2 className={`${h2} mb-3`}>Platforms</h2>
            <ul className="flex flex-wrap gap-1.5">
              {platforms.map((p) => (
                <li key={platformName(p)} className="rounded-md border border-line px-1.5 py-0.5 font-mono text-[11.5px] text-muted">
                  {platformName(p)}
                </li>
              ))}
            </ul>
          </section>
        )}
      </aside>
    </div>
  );
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex items-baseline justify-between gap-4">
      <dt className="text-muted">{label}</dt>
      <dd className="min-w-0 truncate font-mono text-[12.5px] tabular-nums">{children}</dd>
    </div>
  );
}

/** How much it's pulled: the total, the last 30 days, and those days as a line. */
function Pulls({ pkg }: { pkg: Package }) {
  const [days, setDays] = useState<number[] | null>(null);
  useEffect(() => {
    let live = true;
    packagesApi.pulls(pkg.owner, pkg.name, 30).then(
      (p) => live && setDays(p.days.map((d) => d.pulls)),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [pkg.owner, pkg.name]);
  if (pkg.pulls === 0) return null;
  return (
    <section>
      <h2 className={`${h2} flex items-center gap-1.5`}>
        <Download className="size-3.5 text-muted" /> Pulls
      </h2>
      <div className="mt-3 flex items-end justify-between gap-4">
        <p>
          <span className="block font-mono text-[22px] leading-none font-medium tracking-[-0.03em] tabular-nums" title={pkg.pulls.toLocaleString("en-US")}>
            {formatCount(pkg.pulls)}
          </span>
          <span className="mt-1.5 block text-[12px] text-muted">
            <span className="font-mono text-fg tabular-nums">{formatCount(pkg.pulls_30d)}</span> in the last 30 days
          </span>
        </p>
        {days && days.some((n) => n > 0) && (
          <span className="text-muted">
            <Sparkline values={days} width={120} height={32} label="Pulls per day, last 30 days" />
          </span>
        )}
      </div>
    </section>
  );
}
