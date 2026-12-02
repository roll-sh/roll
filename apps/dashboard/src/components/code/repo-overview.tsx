import { BookOpen, Bot, ExternalLink, File, FileSymlink, Folder, FolderGit2, GitBranch, GitMerge } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { codeApi, firstLine, formatMergeRate, shortId, type ChangesetSummary, type Readme, type Repo, type Tree, type TreeEntry } from "@/lib/code-api";
import { formatCount } from "@/lib/redis-api";
import { formatDate } from "@/lib/time";
import { useWorkspace } from "@/lib/workspace-store";
import { LiveChart } from "../queues/live-chart";
import { CopyBlock } from "../repo/clone-box";
import { Languages } from "../repo/meta";
import { changesetHref } from "../repo/paths";
import { ago } from "../ui";
import { ProjectIcon } from "../workspace/project-icon";
import { GitHubMark, MirrorDot, Protection, type RatePoint } from "./shared";

const sheet = "min-w-0 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";
const heading = "text-[12.5px] font-semibold tracking-[-0.015em]";

/** Where a press on the overview goes: a file or folder in the Code tab, or another tab. */
export interface OverviewLinks {
  onOpen: (path: string, kind: "dir" | "file") => void;
  onTab: (tab: "changes" | "work" | "settings") => void;
  /** Opens "Connect an agent". */
  onAgent: () => void;
}

/**
 * A repository's first page: what's in it (the files at the default branch's head, then its
 * README), and beside that what it is and what's happening in it. An empty one says how to put
 * code in instead of showing zeros.
 */
export function RepoOverview({
  repo,
  rate,
  current,
  live,
  links,
}: {
  repo: Repo;
  rate: RatePoint[];
  current: number;
  live: boolean;
  links: OverviewLinks;
}) {
  const head = useHead(repo);
  return (
    <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1fr)_19rem] 2xl:grid-cols-[minmax(0,1fr)_22rem]">
      <div className="min-w-0 space-y-4">
        {repo.import && repo.import.state !== "done" && <Importing repo={repo} />}
        {repo.head ? (
          // On a very wide panel the README sits beside the files, so its lines stay a readable length.
          <div className={`grid items-start gap-4 ${head.readme ? "min-[2000px]:grid-cols-[minmax(0,5fr)_minmax(0,7fr)]" : ""}`}>
            <Files repo={repo} tree={head.tree} last={head.log?.[0] ?? null} onOpen={links.onOpen} />
            {head.readme && <ReadmeSheet doc={head.readme} />}
          </div>
        ) : (
          repo.import?.state !== "importing" && <GetStarted repo={repo} onAgent={links.onAgent} />
        )}
      </div>
      <aside className="min-w-0 space-y-4">
        <About repo={repo} onSettings={() => links.onTab("settings")} />
        {(repo.head || repo.stats.open_changes > 0 || repo.stats.open_work > 0) && (
          <Activity repo={repo} log={head.log} rate={rate} current={current} live={live} onTab={links.onTab} />
        )}
      </aside>
    </div>
  );
}

/** The default branch's head: its root listing, its latest changesets and its README, read again when the head moves. */
function useHead(repo: Repo) {
  const [tree, setTree] = useState<Tree | null>(null);
  const [log, setLog] = useState<ChangesetSummary[] | null>(null);
  const [readme, setReadme] = useState<Readme | null>(null);
  const { full_name, default_branch, head, readme: readmePath } = repo;
  useEffect(() => {
    if (!head) return;
    let alive = true;
    codeApi.tree(full_name, default_branch).then((t) => alive && setTree(t), () => {});
    codeApi.log(full_name, { rev: default_branch, limit: 6 }).then((p) => alive && setLog(p.items), () => alive && setLog([]));
    if (readmePath) codeApi.readme(full_name, default_branch).then((d) => alive && setReadme(d), () => alive && setReadme(null));
    else setReadme(null);
    return () => {
      alive = false;
    };
  }, [full_name, default_branch, head, readmePath]);
  return { tree, log, readme };
}

// ── files ──

function EntryIcon({ e }: { e: TreeEntry }) {
  if (e.kind === "dir") return <Folder className="size-3.5 shrink-0 text-muted" fill="currentColor" fillOpacity={0.14} />;
  if (e.kind === "symlink") return <FileSymlink className="size-3.5 shrink-0 text-subtle" />;
  if (e.kind === "submodule") return <FolderGit2 className="size-3.5 shrink-0 text-subtle" />;
  return <File className="size-3.5 shrink-0 text-subtle" />;
}

/** The root of the tree: the latest change on top, then each entry with the change that last touched it. */
function Files({ repo, tree, last, onOpen }: { repo: Repo; tree: Tree | null; last: ChangesetSummary | null; onOpen: OverviewLinks["onOpen"] }) {
  const entries = tree
    ? [...tree.entries].sort((a, b) => Number(b.kind === "dir") - Number(a.kind === "dir") || a.name.localeCompare(b.name, "en", { numeric: true }))
    : null;
  return (
    <section className={`${sheet} arrive overflow-hidden`}>
      <div className="flex h-10 items-center gap-2.5 px-3.5 text-[12px]">
        <span className="flex h-6 shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-1.5 font-mono text-[11px] inset-shadow-highlight">
          <GitBranch className="size-3.5 text-subtle" />
          {repo.default_branch}
        </span>
        {last ? (
          <>
            <span className="shrink-0 font-medium">{last.author.name}</span>
            <Link href={changesetHref(repo.full_name, last.id)} className="min-w-0 truncate text-muted hover:text-fg">
              {firstLine(last.message) || "(no message)"}
            </Link>
            <span className="ml-auto shrink-0 font-mono text-[10.5px] text-subtle max-sm:hidden">
              {shortId(last.id)} · {ago(last.author.time)}
            </span>
          </>
        ) : (
          <span className="h-2.5 w-40 rounded bg-fg/[0.06]" />
        )}
        <span className={`shrink-0 text-[11.5px] text-muted max-md:hidden ${last ? "" : "ml-auto"}`}>
          <span className="font-mono tabular-nums">{formatCount(repo.stats.changesets)}</span> {repo.stats.changesets === 1 ? "changeset" : "changesets"}
        </span>
      </div>
      <ul className="border-t border-line p-1.5">
        {entries === null
          ? Array.from({ length: 5 }, (_, i) => (
              <li key={i} className="flex h-8 items-center gap-2.5 px-2">
                <span className="size-3.5 rounded bg-fg/[0.06]" />
                <span className="h-2.5 rounded bg-fg/[0.06]" style={{ width: `${14 + ((i * 37) % 22)}%` }} />
              </li>
            ))
          : entries.map((e) => (
              <li key={e.path}>
                <button
                  type="button"
                  disabled={e.kind === "submodule"}
                  onClick={() => onOpen(e.path, e.kind === "dir" ? "dir" : "file")}
                  className="grid h-8 w-full grid-cols-[minmax(0,2fr)_minmax(0,3fr)_4.5rem] items-center gap-3 rounded-lg px-2 text-left text-[12.5px] transition-colors duration-150 hover:bg-fg/[0.04] focus-visible:bg-fg/[0.06] disabled:hover:bg-transparent max-sm:grid-cols-[minmax(0,1fr)_4.5rem]"
                >
                  <span className="flex min-w-0 items-center gap-2.5">
                    <EntryIcon e={e} />
                    <span title={e.name} className="truncate">{e.name}</span>
                  </span>
                  <span className="truncate text-[12px] text-muted max-sm:hidden">{e.last_change ? firstLine(e.last_change.message) : ""}</span>
                  <span className="text-right text-[11px] whitespace-nowrap text-subtle tabular-nums">{e.last_change ? ago(e.last_change.time) : ""}</span>
                </button>
              </li>
            ))}
        {entries?.length === 0 && <li className="px-2 py-3 text-[12px] text-subtle">Nothing at the root.</li>}
      </ul>
    </section>
  );
}

function ReadmeSheet({ doc }: { doc: Readme }) {
  return (
    <section className={`${sheet} arrive overflow-hidden`}>
      <div className="flex h-10 items-center gap-2 border-b border-line px-3.5">
        <BookOpen className="size-3.5 text-subtle" />
        <h2 className={heading}>{doc.path.split("/").pop()}</h2>
      </div>
      {/* The API sanitizes this HTML (docs/code/http-api.md). */}
      <div className="markdown px-6 py-5 sm:px-8 sm:py-6" dangerouslySetInnerHTML={{ __html: doc.html }} />
    </section>
  );
}

// ── empty ──

const WAYS = ["Push what you have", "Start fresh", "Without git"] as const;

/** An empty repository: how the first commit gets there, one way at a time. */
function GetStarted({ repo, onAgent }: { repo: Repo; onAgent: () => void }) {
  const [way, setWay] = useState<(typeof WAYS)[number]>(WAYS[0]);
  const push = `git remote add origin ${repo.clone_url}\ngit push -u origin ${repo.default_branch}`;
  const text: Record<(typeof WAYS)[number], [string, string]> = {
    "Push what you have": ["In a folder that's already a git repository:", push],
    "Start fresh": [
      "In a new folder:",
      `echo "# ${repo.name}" > README.md\ngit init -b ${repo.default_branch} && git add . && git commit -m "First commit"\n${push}`,
    ],
    "Without git": [
      "Land a change straight through the API, the way an agent does:",
      `curl -X POST ${codeApi.url(repo.full_name)}/land \\\n  -H "authorization: Bearer $ROLL_TOKEN" -H "content-type: application/json" \\\n  -d '{"base": "${repo.default_branch}", "message": "First commit",\n       "files": {"README.md": {"content": "# ${repo.name}\\n"}}}'`,
    ],
  };
  const [lead, code] = text[way];
  return (
    <section className={`${sheet} arrive`}>
      <div className="px-5 pt-5">
        <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Push the first commit</h2>
        <p className="mt-1 text-[12.5px] leading-relaxed text-muted">
          {repo.name} has no code yet. Whatever lands on <span className="font-mono text-[12px] text-fg">{repo.default_branch}</span> shows up here.
        </p>
        <div className="mt-4 inline-flex rounded-lg border border-line-2 bg-canvas p-0.5" role="group" aria-label="How">
          {WAYS.map((w) => (
            <button
              key={w}
              type="button"
              aria-pressed={w === way}
              onClick={() => setWay(w)}
              className={`h-7 rounded-md px-2.5 text-[12px] whitespace-nowrap transition-colors duration-150 ${w === way ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
            >
              {w}
            </button>
          ))}
        </div>
      </div>
      <div className="space-y-2 px-5 pt-3 pb-5">
        <p className="text-[12px] text-muted">{lead}</p>
        <CopyBlock text={code} />
        <p className="text-[11.5px] text-subtle">
          A push to <span className="font-mono">{repo.default_branch}</span> lands. A push to any other branch opens a change.
        </p>
      </div>
      <div className="flex flex-wrap items-center gap-3 border-t border-line px-5 py-3">
        <Bot className="size-3.5 shrink-0 text-subtle" />
        <p className="min-w-0 flex-1 text-[12px] text-muted">Or let an agent write it: roll code is an MCP server, so it needs no checkout.</p>
        <button type="button" onClick={onAgent} className="flex h-7 items-center rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3">
          Connect an agent
        </button>
      </div>
    </section>
  );
}

function Importing({ repo }: { repo: Repo }) {
  const im = repo.import!;
  if (im.state === "error") return <p className="rounded-xl border border-danger/40 bg-danger/10 px-3.5 py-2.5 text-[12.5px] text-danger">The import from GitHub failed: {im.error}</p>;
  const share = im.total ? Math.min(1, im.commits / im.total) : null;
  return (
    <section className={`${sheet} px-3.5 py-3`} role="status">
      <div className="flex items-center gap-2 text-[12.5px]">
        <span className="shimmer font-medium">Importing history from GitHub</span>
        <span className="ml-auto font-mono text-[11px] text-subtle tabular-nums">
          {formatCount(im.commits)}
          {im.total ? ` / ${formatCount(im.total)}` : ""} commits
        </span>
      </div>
      <div className="mt-2.5 h-1 overflow-hidden rounded-full bg-fg/[0.07]">
        <div className="h-full rounded-full bg-accent transition-[width] duration-300" style={{ width: share === null ? "12%" : `${Math.max(2, share * 100)}%` }} />
      </div>
    </section>
  );
}

// ── the rail ──

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-h-7 items-center justify-between gap-3 text-[12px]">
      <dt className="shrink-0 text-muted">{label}</dt>
      <dd className="flex min-w-0 items-center gap-1.5 truncate text-right">{children}</dd>
    </div>
  );
}

/** What the repository is: its description, the project it's in, and how it's kept. */
function About({ repo, onSettings }: { repo: Repo; onSettings: () => void }) {
  const ws = useWorkspace();
  const project = ws.projects.find((p) => p.resources.some((r) => r.kind === "repo" && r.ref === repo.full_name));
  const gh = repo.github;
  return (
    <section className={sheet}>
      <div className="flex h-10 items-center px-3.5">
        <h2 className={heading}>About</h2>
      </div>
      <div className="px-3.5 pb-3">
        {repo.description ? (
          <p className="pb-2.5 text-[12.5px] leading-relaxed text-muted">{repo.description}</p>
        ) : (
          <button type="button" onClick={onSettings} className="pb-2.5 text-[12px] text-subtle transition-colors hover:text-fg">
            Add a description
          </button>
        )}
        <dl className="border-t border-line pt-1.5">
          <Row label="Project">
            {project ? (
              <Link href={`/dashboard/projects/${project.id}`} className="flex min-w-0 items-center gap-1.5 hover:underline">
                <ProjectIcon project={project} className="size-4" />
                <span className="truncate">{project.name}</span>
              </Link>
            ) : (
              <span className="text-subtle">None</span>
            )}
          </Row>
          <Row label="Visibility">{repo.visibility === "private" ? "Private" : "Public"}</Row>
          <Row label="Lands">{repo.land_policy === "post_merge" ? "When it merges cleanly" : "Through the merge queue"}</Row>
          {gh ? (
            <>
              <Row label="GitHub">
                <a href={gh.url} target="_blank" rel="noreferrer" className="flex min-w-0 items-center gap-1.5 hover:underline">
                  <GitHubMark className="size-3.5 shrink-0" />
                  <span className="truncate">
                    {gh.owner}/{gh.repo}
                  </span>
                  <ExternalLink className="size-3.5 shrink-0 text-subtle" />
                </a>
              </Row>
              <Row label="Mirror">
                <MirrorDot state={gh.mirror.state} />
                {gh.mirror.state === "ok" ? "In sync" : gh.mirror.state}
                {gh.mirror.behind > 0 && <span className="font-mono text-[11px] text-subtle">{formatCount(gh.mirror.behind)} behind</span>}
              </Row>
              <Row label={repo.default_branch}>
                <Protection value={gh.default_branch_protected} />
              </Row>
            </>
          ) : (
            <Row label="Kept">On roll</Row>
          )}
          <Row label="Created">{formatDate(repo.created_at)}</Row>
        </dl>
        {gh?.mirror.error && <p className="mt-2 text-[11.5px] text-danger">{gh.mirror.error}</p>}
        {Object.keys(repo.languages).length > 0 && (
          <div className="mt-2 border-t border-line pt-3.5">
            <Languages languages={repo.languages} />
          </div>
        )}
      </div>
    </section>
  );
}

/** What's open and what landed last; the chart only while something is landing. */
function Activity({
  repo,
  log,
  rate,
  current,
  live,
  onTab,
}: {
  repo: Repo;
  log: ChangesetSummary[] | null;
  rate: RatePoint[];
  current: number;
  live: boolean;
  onTab: OverviewLinks["onTab"];
}) {
  const s = repo.stats;
  const landing = rate.some((p) => p.merges > 0);
  const figure = "flex flex-1 flex-col rounded-lg px-2 py-1.5 text-left transition-colors duration-150";
  return (
    <section className={sheet}>
      <div className="flex h-10 items-center gap-2 px-3.5">
        <h2 className={heading}>Activity</h2>
        {current > 0 && (
          <span className="ml-auto flex items-center gap-1.5 font-mono text-[10.5px] text-muted">
            <i aria-hidden className="size-1.5 rounded-full bg-accent" />
            landing {formatMergeRate(current)}
          </span>
        )}
      </div>
      <div className="flex gap-1 px-1.5 pb-1.5">
        <button type="button" onClick={() => onTab("changes")} className={`${figure} hover:bg-fg/[0.04]`}>
          <b className="font-mono text-[15px] font-semibold tabular-nums">{formatCount(s.open_changes)}</b>
          <span className="text-[11px] text-muted">open {s.open_changes === 1 ? "change" : "changes"}</span>
        </button>
        <button type="button" onClick={() => onTab("work")} className={`${figure} hover:bg-fg/[0.04]`}>
          <b className="font-mono text-[15px] font-semibold tabular-nums">{formatCount(s.open_work)}</b>
          <span className="text-[11px] text-muted">work {s.open_work === 1 ? "item" : "items"}</span>
        </button>
        <span className={figure}>
          <b className="font-mono text-[15px] font-semibold tabular-nums">{formatCount(s.merges_today)}</b>
          <span className="text-[11px] text-muted">landed today</span>
        </span>
      </div>
      {landing && (
        <div className="border-t border-line">
          <LiveChart points={rate} series={[{ key: "merges", label: "merges", tone: "fg", fill: true }]} format={formatMergeRate} height={64} live={live} empty="" />
        </div>
      )}
      {log && log.length > 0 && (
        <ul className="border-t border-line p-1.5">
          {log.map((c) => (
            <li key={c.id}>
              <Link href={changesetHref(repo.full_name, c.id)} className="flex items-start gap-2.5 rounded-lg px-2 py-1.5 transition-colors duration-150 hover:bg-fg/[0.04]">
                <GitMerge className="mt-0.5 size-3.5 shrink-0 text-ok" />
                <span className="min-w-0 flex-1 leading-tight">
                  <span className="block truncate text-[12.5px]">{firstLine(c.message) || "(no message)"}</span>
                  <span className="block truncate text-[11px] text-subtle">
                    {c.author.name} · {ago(c.author.time)}
                  </span>
                </span>
              </Link>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
