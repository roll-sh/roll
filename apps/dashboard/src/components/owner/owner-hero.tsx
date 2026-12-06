import { DotField } from "@roll/brand";
import { BookMarked, FolderKanban, LayoutGrid, Link2, Settings, Users, type LucideIcon } from "lucide-react";
import { Link } from "@/components/link";
import { useMarkStateValue } from "@/components/mark-state";
import { Monogram } from "@/components/repo/avatar";
import { PAGE } from "@/components/repo/public-header";
import type { Owner } from "@/lib/code-api";
import type { OwnerTab } from "@/lib/owner-page";
import { formatCount } from "@/lib/redis-api";
import { formatDate } from "@/lib/time";

const TAB: Record<OwnerTab, { label: string; icon: LucideIcon }> = {
  overview: { label: "Overview", icon: LayoutGrid },
  repositories: { label: "Repositories", icon: BookMarked },
  projects: { label: "Projects", icon: FolderKanban },
  people: { label: "People", icon: Users },
  settings: { label: "Settings", icon: Settings },
};

/**
 * Who the owner is, over a quiet dot field that follows the shared mark (it sweeps while roll
 * thinks): monogram, name, handle, bio, link and joined date, then the page's tabs.
 */
export function OwnerHero({
  owner: o,
  repos,
  merges,
  tabs,
  tab,
}: {
  owner: Owner;
  repos: number;
  merges: number;
  tabs: OwnerTab[];
  tab: OwnerTab;
}) {
  const mode = useMarkStateValue();
  return (
    <section className="relative isolate overflow-hidden border-b border-line">
      <DotField
        spacing={22}
        radius={120}
        mode={mode === "thinking" || mode === "deploying" ? "thinking" : "idle"}
        className="-z-10 text-fg opacity-70 [mask-image:linear-gradient(to_bottom,black,transparent_85%)]"
      />
      <div className={`${PAGE} pt-10 sm:pt-14`}>
        <div className="flex flex-col gap-6 sm:flex-row sm:items-end">
          <span className="rounded-full bg-bg sm:hidden">
            <Monogram name={o.name} size={72} org={o.kind === "org"} />
          </span>
          <span className="hidden rounded-full bg-bg sm:block">
            <Monogram name={o.name} size={96} org={o.kind === "org"} />
          </span>
          <div className="min-w-0 flex-1">
            <h1 className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[28px] leading-tight font-semibold tracking-[-0.05em] sm:text-[34px]">
              <span className="min-w-0 truncate">{o.display_name || o.name}</span>
              {o.kind === "org" && (
                <span className="rounded-full border border-line bg-bg px-2 py-0.5 text-[11px] font-normal tracking-normal text-muted">organisation</span>
              )}
            </h1>
            <p className="mt-1 font-mono text-[13px] text-subtle">@{o.name}</p>
            {o.bio && <p className="mt-3 max-w-2xl text-[14px] leading-relaxed text-pretty text-muted">{o.bio}</p>}
            <dl className="mt-4 flex flex-wrap items-center gap-x-5 gap-y-1.5 text-[13px] text-muted">
              {o.url && (
                <div className="flex min-w-0 items-center gap-1.5">
                  <Link2 className="size-3.5 shrink-0 text-subtle" />
                  <a href={o.url} rel="nofollow noreferrer" target="_blank" className="truncate text-accent hover:underline">
                    {o.url.replace(/^https?:\/\//, "")}
                  </a>
                </div>
              )}
              <div className="text-subtle">Joined {formatDate(o.created_at)}</div>
              <div>
                <span className="font-mono text-fg tabular-nums">{formatCount(repos)}</span> {repos === 1 ? "repository" : "repositories"}
              </div>
              <div>
                <span className="font-mono text-fg tabular-nums">{formatCount(merges)}</span> {merges === 1 ? "merge" : "merges"} today
              </div>
            </dl>
          </div>
        </div>
        <nav className="mt-8 -mb-px flex gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Owner">
          {tabs.map((t) => {
            const { label, icon: Icon } = TAB[t];
            const active = t === tab;
            return (
              <Link
                key={t}
                href={t === "overview" ? `/${o.name}` : `/${o.name}?tab=${t}`}
                aria-current={active ? "page" : undefined}
                className={`flex shrink-0 items-center gap-1.5 border-b-[1.5px] px-2.5 pt-1 pb-3 text-[13.5px] transition-colors duration-150 ${
                  active ? "border-fg font-medium text-fg" : "border-transparent text-muted hover:text-fg"
                }`}
              >
                <Icon className="size-4" />
                {label}
                {t === "repositories" && <span className="rounded-full bg-panel-2 px-1.5 font-mono text-[10.5px] text-muted tabular-nums">{repos}</span>}
              </Link>
            );
          })}
        </nav>
      </div>
    </section>
  );
}
