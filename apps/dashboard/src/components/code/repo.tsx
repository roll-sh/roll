import { ChevronDown, ExternalLink, GitBranch } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { cloneCommand, codeApi, type Repo } from "@/lib/code-api";
import { shortId } from "@/lib/code-names";
import { canWrite, queueStripText, summaryFromEvent, summaryFromStats, type QueueSummary } from "@/lib/queue";
import { Dialog } from "../agents/ui/dialog";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../agents/ui/popover";
import { CopyBlock, CopyLine } from "../repo/clone-box";
import { RepoMark } from "./host-mark";
import { CodeShell } from "./shell";
import { ago, ErrorNote } from "../ui";
import { CodeBrowser } from "./browser";
import { CodeSearch } from "./search";
import { ChangesTab } from "./changes";
import { ConnectAgent } from "./connect-agent";
import { QueueTab } from "./queue";
import { RepoOverview } from "./repo-overview";
import { SettingsTab } from "./repo-settings";
import { repoCrumb, RepoGate, useRepo } from "./frame";
import { useAction, useRepoEvents, VisibilityBadge } from "./shared";
import { WorkTab } from "./work";

const TABS = ["overview", "work", "changes", "queue", "code", "settings"] as const;
type Tab = (typeof TABS)[number];

const raised = "flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3";
const solid = "flex h-7 shrink-0 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90";

export function CodeRepo({ fullName }: { fullName: string }) {
  const navigate = useNavigate();
  const { repo, info, offline, missing, refresh } = useRepo(fullName);
  const { busy, error, setError, run } = useAction(refresh);
  const [tab, setTabRaw] = useState<Tab>("overview");
  // Where the Code tab opens, when the overview's file list sent the reader there.
  const [at, setAt] = useState<{ dir: string; file: string | null } | undefined>();
  const [agent, setAgent] = useState(false);
  // Bumped by change/work/check/preview/queue events so open tabs refetch.
  const [tick, setTick] = useState(0);
  const [queueNow, setQueueNow] = useState<QueueSummary | null>(null);
  const events = useRepoEvents(repo?.full_name ?? null, {
    fallbackRate: repo?.stats.merges_per_s,
    onOther: () => setTick((t) => t + 1),
    onQueue: (e) => setQueueNow(summaryFromEvent(e)),
  });

  useEffect(() => {
    // `#settings/landing` opens a section of the tab.
    const h = window.location.hash.slice(1).split("/")[0] as Tab;
    if (TABS.includes(h)) setTabRaw(h);
  }, []);
  const setTab = (t: Tab) => {
    setTabRaw(t);
    setError(null);
    window.history.replaceState(null, "", t === "overview" ? window.location.pathname : `#${t}`);
  };

  return (
    <RepoGate id={fullName} crumb={repoCrumb(fullName)} offline={offline} missing={missing} ready={!!repo && !!info}>
      {() => {
        const r = repo!;
        const queue = r.land_policy === "post_merge" ? null : (queueStripText(queueNow ?? summaryFromStats(r.stats)) ?? "merge queue");
        const count = (t: Tab) => (t === "work" ? r.stats.open_work : t === "changes" ? r.stats.open_changes : t === "queue" && r.land_policy !== "post_merge" ? (queueNow?.depth ?? r.stats.queue_depth) : 0);
        return (
          <CodeShell crumb={repoCrumb(r.full_name)}>
            <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-3">
              <div className="flex min-w-0 items-center gap-3">
                <RepoMark host={r.source} size={40} />
                <div className="min-w-0">
                  <h1 className="flex items-center gap-2.5 text-[20px] leading-tight font-semibold tracking-[-0.035em]">
                    <span className="truncate">
                      <Link href={`/dashboard/code/${r.owner}`} className="font-normal text-muted transition-colors hover:text-fg">
                        {r.owner}
                      </Link>
                      <span className="font-normal text-subtle"> / </span>
                      {r.name}
                    </span>
                    <VisibilityBadge visibility={r.visibility} />
                  </h1>
                  <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[12px] text-muted">
                    <span className="inline-flex items-center gap-1 font-mono text-[11.5px]">
                      <GitBranch className="size-3.5 text-subtle" />
                      {r.default_branch}
                    </span>
                    <span className="text-subtle">·</span>
                    {r.head ? <span className="font-mono text-[11.5px] text-subtle">{shortId(r.head)}</span> : <span>No commits yet</span>}
                    {r.head && (
                      <>
                        <span className="text-subtle">·</span>
                        <span>updated {ago(r.updated_at)}</span>
                      </>
                    )}
                    {queue && (
                      <>
                        <span className="text-subtle">·</span>
                        <span>{queue}</span>
                      </>
                    )}
                  </p>
                </div>
              </div>
              <div className="flex items-center gap-1.5">
                <button type="button" onClick={() => setAgent(true)} className={raised}>
                  Connect an agent
                </button>
                <CloneButton repo={r} />
                <Link href={`/${r.full_name}`} title="View its public page" aria-label="View its public page" className="grid size-7 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
                  <ExternalLink className="size-3.5" />
                </Link>
              </div>
            </div>

            <nav className="mt-5 flex gap-0.5 overflow-x-auto scroll-fade-x border-b border-line" aria-label="Repository sections">
              {TABS.map((t) => (
                <button
                  key={t}
                  onClick={() => {
                    setAt(undefined);
                    setTab(t);
                  }}
                  aria-current={t === tab ? "page" : undefined}
                  className={`relative flex h-9 shrink-0 items-center px-2.5 text-[12.5px] capitalize transition-colors duration-150 ${t === tab ? "font-medium text-fg" : "text-muted hover:text-fg"}`}
                >
                  {t}
                  {count(t) > 0 && (
                    <span className={`ml-1.5 rounded-full px-1.5 py-px font-mono text-[10px] font-normal tabular-nums ${t === "queue" ? "bg-accent/15 text-accent" : "bg-fg/[0.07] text-muted"}`}>{count(t)}</span>
                  )}
                  <span className={`absolute inset-x-2 -bottom-px h-[1.5px] rounded-full bg-fg transition-opacity duration-150 ${t === tab ? "opacity-100" : "opacity-0"}`} />
                </button>
              ))}
            </nav>

            <ErrorNote error={error} />

            <div className="mt-5">
              {tab === "overview" && (
                <RepoOverview
                  repo={r}
                  rate={events.rate}
                  current={events.current}
                  live={events.open}
                  links={{
                    onOpen: (path, kind) => {
                      setAt(kind === "dir" ? { dir: path, file: null } : { dir: path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "", file: path });
                      setTab("code");
                    },
                    onTab: setTab,
                    onAgent: () => setAgent(true),
                  }}
                />
              )}
              {tab === "work" && <WorkTab repo={r} tick={tick} busy={busy} run={run} />}
              {tab === "changes" && <ChangesTab repo={r} tick={tick} />}
              {tab === "queue" && <QueueTab repo={r} info={info!} tick={tick} busy={busy} run={run} />}
              {tab === "code" && (
                <div className="space-y-4">
                  {r.head && <CodeSearch repo={r.full_name} />}
                  <CodeBrowser key={r.id} repo={r} at={at} />
                </div>
              )}
              {tab === "settings" && (
                <SettingsTab
                  key={r.id}
                  repo={r}
                  info={info!}
                  tick={tick}
                  busy={busy}
                  run={run}
                  onRenamed={(full) => navigate({ href: `/dashboard/code/${full}#settings`, replace: true })}
                  onDeleted={() => navigate({ href: "/dashboard/code" })}
                />
              )}
            </div>

            <Dialog open={agent} onClose={() => setAgent(false)} title="Connect an agent">
              <ConnectAgent bare owner={r.owner} info={info} manage={canWrite(info!, { owner: r.owner })} />
            </Dialog>
          </CodeShell>
        );
      }}
    </RepoGate>
  );
}

/** "Clone": the command, and landing without a checkout, behind one button. */
function CloneButton({ repo }: { repo: Repo }) {
  const land = `curl -X POST \\
  ${codeApi.url(repo.full_name)}/land \\
  -H 'content-type: application/json' \\
  -d '{"base":"${repo.default_branch}","message":"Fix typo",
       "files":{"README.md":{"content":"…"}}}'`;
  return (
    <Popover>
      <PopoverTrigger className={solid}>
        Clone <ChevronDown className="size-3.5 opacity-60" />
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={8} className="w-[min(32rem,calc(100vw-1rem))] flex-col gap-2 overflow-y-auto rounded-xl p-3.5">
        <PopoverTitle className="text-[12.5px] font-semibold tracking-[-0.015em]">Clone</PopoverTitle>
        <CopyLine text={cloneCommand(repo)} />
        <p className="text-[11.5px] text-subtle">
          A push to <span className="font-mono">{repo.default_branch}</span> lands. A push to any other branch opens a change.
        </p>
        <p className="mt-2 text-[12.5px] font-semibold tracking-[-0.015em]">Land without a checkout</p>
        <CopyBlock text={land} />
        <p className="text-[11.5px] text-subtle">
          Answers with the landed changeset, or <span className="font-mono">409</span> and the conflicting paths.
        </p>
      </PopoverPopup>
    </Popover>
  );
}
