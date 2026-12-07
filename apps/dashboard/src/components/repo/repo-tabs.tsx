import { CircleDot, CirclePlay, Code2, GitCommitHorizontal, GitPullRequest, ListOrdered, Search, Settings, type LucideIcon } from "lucide-react";
import { useLocation } from "@tanstack/react-router";
import { Link } from "@/components/link";
import { tabLink } from "@/components/tab-link";
import type { Repo } from "@/lib/code-api";

interface Tab {
  label: string;
  icon: LucideIcon;
  href: string;
  count?: number;
  /** An accent count: work in flight (the queue). */
  busy?: boolean;
  match: (path: string) => boolean;
}

/** The repo's sections for this viewer: everyone reads; the queue on merge-queue repos; settings for writers. */
export function repoTabs(repo: Repo, writer: boolean): Tab[] {
  const base = `/${repo.full_name}`;
  const under = (seg: string) => (p: string) => p === `${base}/${seg}` || p.startsWith(`${base}/${seg}/`);
  const tabs: Tab[] = [
    { label: "Code", icon: Code2, href: base, match: (p) => p === base || /\/(tree|blob)\//.test(p.slice(base.length)) },
    {
      label: "Commits",
      icon: GitCommitHorizontal,
      href: `${base}/commits/${encodeURIComponent(repo.default_branch)}`,
      match: (p) => /^\/(commits|changeset)\//.test(p.slice(base.length)),
    },
    { label: "Pull requests", icon: GitPullRequest, href: `${base}/changes`, count: repo.stats.open_changes, match: under("changes") },
    { label: "Issues", icon: CircleDot, href: `${base}/work`, count: repo.stats.open_work, match: under("work") },
  ];
  if (repo.land_policy !== "post_merge") tabs.push({ label: "Queue", icon: ListOrdered, href: `${base}/queue`, count: repo.stats.queue_depth, busy: true, match: under("queue") });
  tabs.push({ label: "CI", icon: CirclePlay, href: `${base}/ci`, match: under("ci") });
  tabs.push({ label: "Search", icon: Search, href: `${base}/search`, match: under("search") });
  if (writer) tabs.push({ label: "Settings", icon: Settings, href: `${base}/settings`, match: under("settings") });
  return tabs;
}

/** The section tabs, the current one underlined; they scroll sideways on a phone. */
export function RepoTabs({ repo, writer }: { repo: Repo; writer: boolean }) {
  const pathname = useLocation({ select: (l) => l.pathname });
  return (
    <nav className="-mb-px -ml-2.5 flex min-w-0 flex-1 gap-1 overflow-x-auto scroll-fade-x [scrollbar-width:none]" aria-label="Repository">
      {repoTabs(repo, writer).map((t) => {
        const active = t.match(pathname);
        const Icon = t.icon;
        return (
          <Link
            key={t.label}
            href={t.href}
            aria-current={active ? "page" : undefined}
            className={tabLink(active)}
          >
            <Icon className="size-4" />
            {t.label}
            {!!t.count && (
              <span className={`rounded-full px-1.5 font-mono text-[10.5px] tabular-nums ${t.busy ? "bg-accent/15 text-accent" : "bg-panel-2 text-muted"}`}>{t.count}</span>
            )}
          </Link>
        );
      })}
    </nav>
  );
}
