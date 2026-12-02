import { ChevronDown, ExternalLink, GitBranch } from "lucide-react";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import {
  cloneCommand,
  codeApi,
  shortId,
  validRepoName,
  type AuditEntry,
  type CodeInfo,
  type LandPolicy,
  type Queue,
  type Visibility,
  type Repo,
} from "@/lib/code-api";
import { auditLabel, canWrite, queueStripText, summaryFromEvent, summaryFromStats, type QueueSummary } from "@/lib/queue";
import { Dialog } from "../agents/ui/dialog";
import { Picker } from "../agents/ui/picker";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "../agents/ui/popover";
import { CopyBlock, CopyLine } from "../repo/clone-box";
import { RepoMark } from "../workspace/repo-picker";
import { CodeShell } from "./shell";
import { ago, btn, Confirm, Connecting, ErrorNote, input, Panel, SaveBar } from "../ui";
import { CodeBrowser } from "./browser";
import { CodeSearch } from "./search";
import { ChangesTab } from "./changes";
import { ConnectAgent } from "./connect-agent";
import { QueueTab } from "./queue";
import { RepoOverview } from "./repo-overview";
import { ReviewSettingsPanel } from "./review-settings";
import { LearningsPanel, ReviewerPanel } from "./reviewer-settings";
import { repoCrumb, RepoGate, useRepo } from "./frame";
import { Field, GitHubMark, MirrorDot, Protection, Segmented, useAction, useRepoEvents, VisibilityBadge, type Run } from "./shared";
import { CiStatusesPanel, WebhooksPanel } from "./webhooks";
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
    const h = window.location.hash.slice(1) as Tab;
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
                <RepoMark github={!!r.github} size={40} />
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
                <Link href={`/${r.full_name}`} title="View on roll.sh" aria-label="View on roll.sh" className="grid size-7 place-items-center rounded-md text-muted transition-colors hover:bg-fg/[0.06] hover:text-fg">
                  <ExternalLink className="size-3.5" />
                </Link>
              </div>
            </div>

            <nav className="mt-5 flex gap-0.5 overflow-x-auto border-b border-line" aria-label="Repository sections">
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

// --- Settings ----------------------------------------------------------------------------------

function GeneralSettings({
  repo,
  busy,
  run,
  onRenamed,
}: {
  repo: Repo;
  busy: string | null;
  run: Run;
  onRenamed: (fullName: string) => void;
}) {
  const [name, setName] = useState(repo.name);
  const [description, setDescription] = useState(repo.description ?? "");
  const [visibility, setVisibility] = useState<Visibility>(repo.visibility);
  const valid = validRepoName(name);
  const dirty = name !== repo.name || description !== (repo.description ?? "") || visibility !== repo.visibility;
  return (
    <Panel title="General">
      <form
        className="space-y-4 px-5 py-4"
        onSubmit={async (e) => {
          e.preventDefault();
          if (!valid) return;
          const out = await run("general", () =>
            codeApi.updateRepo(repo.full_name, {
              name: name === repo.name ? undefined : name,
              description,
              visibility,
            }),
          );
          if (out && out.full_name !== repo.full_name) onRenamed(out.full_name);
        }}
      >
        <div className="grid gap-4 sm:grid-cols-2">
          <Field label="Name" hint={name !== repo.name ? `${repo.owner}/${repo.name} will redirect here` : `${repo.owner}/…`}>
            <input
              value={name}
              onChange={(e) => setName(e.target.value)}
              spellCheck={false}
              className={`${input} w-full font-mono text-[12px]`}
            />
          </Field>
          <Field
            label="Visibility"
            hint={visibility === "public" ? "anyone can read it on roll.sh and clone it" : "readable with a token only"}
          >
            <Segmented
              value={visibility}
              options={[
                { label: "public", value: "public" },
                { label: "private", value: "private" },
              ]}
              onChange={setVisibility}
            />
          </Field>
        </div>
        <Field label="Description">
          <input
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="One line about this repository"
            className={`${input} w-full`}
          />
        </Field>
        {!valid && <p className="text-[12px] text-danger">Use 1–100 letters, digits, ., - or _ (not ending in .git).</p>}
        <SaveBar
          dirty={dirty}
          invalid={!valid}
          busy={busy === "general"}
          onReset={() => {
            setName(repo.name);
            setDescription(repo.description ?? "");
            setVisibility(repo.visibility);
          }}
        />
      </form>
    </Panel>
  );
}

/** `required_checks` is the old name of `queue`; the server still accepts and may echo it. */
const policyOf = (p: string): LandPolicy => (p === "post_merge" ? "post_merge" : "queue");

const POLICY_HINT: Record<LandPolicy, string> = {
  post_merge: "land when it merges cleanly; checks run on main after, and a failure opens a work item (or a revert)",
  queue: "every change is tested in a batch on top of main before it lands; failing changes are ejected",
};

function SettingsTab({
  repo,
  info,
  tick,
  busy,
  run,
  onRenamed,
  onDeleted,
}: {
  repo: Repo;
  info: CodeInfo;
  tick: number;
  busy: string | null;
  run: Run;
  onRenamed: (fullName: string) => void;
  onDeleted: () => void;
}) {
  const [policy, setPolicy] = useState<LandPolicy>(policyOf(repo.land_policy));
  const [parsed, setChecks] = useState<string[]>(repo.required_checks);
  const [deleting, setDeleting] = useState(false);
  const reported = useReportedChecks(repo.full_name, repo.default_branch);
  const dirty = policy !== policyOf(repo.land_policy) || parsed.join(",") !== repo.required_checks.join(",");

  return (
    <div className="space-y-4">
      <GeneralSettings repo={repo} busy={busy} run={run} onRenamed={onRenamed} />
      <Panel title="Landing">
        <form
          className="space-y-4 px-5 py-4"
          onSubmit={(e) => {
            e.preventDefault();
            run("settings", () => codeApi.updateRepo(repo.full_name, { land_policy: policy, required_checks: parsed }));
          }}
        >
          <div className="grid gap-4 sm:grid-cols-2">
            <Field label="Policy" hint={POLICY_HINT[policy]}>
              <Segmented
                value={policy}
                options={[
                  { label: "post-merge", value: "post_merge" },
                  { label: "merge queue", value: "queue" },
                ]}
                onChange={setPolicy}
              />
            </Field>
            <Field label="Required checks" hint="each change must pass these before it's queued: roll.toml checks or any reported over the API">
              <Picker
                label="Required checks"
                multiple
                value={parsed}
                onChange={setChecks}
                options={reported.map((c) => ({ id: c, label: c, hint: `reported on ${repo.default_branch}` }))}
                custom
                mono
                disabled={policy === "post_merge"}
                placeholder="test, lint"
              />
            </Field>
          </div>
          <SaveBar
            dirty={dirty}
            busy={busy === "settings"}
            onReset={() => {
              setPolicy(policyOf(repo.land_policy));
              setChecks(repo.required_checks);
            }}
          />
        </form>
      </Panel>

      <QueueSettings repo={repo} tick={tick} />
      <ReviewSettingsPanel repo={repo} writer={canWrite(info, repo)} tick={tick} busy={busy} run={run} />
      <ReviewerPanel repo={repo} writer={canWrite(info, repo)} tick={tick} busy={busy} run={run} />
      <LearningsPanel repo={repo} writer={canWrite(info, repo)} tick={tick} busy={busy} run={run} />
      <WebhooksPanel repo={repo} writer={canWrite(info, repo)} busy={busy} run={run} />
      <CiStatusesPanel repo={repo} />
      {canWrite(info, repo) && <AuditLog repo={repo} tick={tick} />}

      <Panel title="GitHub">
        <div className="space-y-3 px-5 py-4 text-[13px]">
          {repo.github ? (
            <>
              <p className="flex items-center gap-2">
                <GitHubMark className="size-3.5" />
                <a href={repo.github.url} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                  {repo.github.owner}/{repo.github.repo}
                </a>
                <span className="font-mono text-[11px] text-subtle">installation {repo.github.installation_id}</span>
              </p>
              <p className="flex items-center gap-2">
                <span className="text-subtle">{repo.default_branch}:</span> <Protection value={repo.github.default_branch_protected} />
              </p>
              {repo.github.default_branch_protected !== true && (
                <p className="max-w-2xl text-[12px] text-muted">
                  roll is the landing authority for this repository and mirrors to GitHub in batches. Protect{" "}
                  <span className="font-mono">{repo.default_branch}</span> on GitHub so only the roll App can push — direct
                  pushes are ingested, but they race the lander and can make a mirror push fail.
                </p>
              )}
              <p className="flex items-center gap-2">
                <span className="text-subtle">Mirror:</span> <MirrorDot state={repo.github.mirror.state} />
                {repo.github.mirror.state === "ok" ? "in sync" : repo.github.mirror.state}
                {repo.github.mirror.last_push_at && (
                  <span className="text-[12px] text-subtle">· pushed {ago(repo.github.mirror.last_push_at)}</span>
                )}
              </p>
              {repo.github.mirror.error && <p className="text-[12px] text-danger">{repo.github.mirror.error}</p>}
            </>
          ) : (
            <p className="text-muted">
              Native repository — not connected to GitHub. Clone it from{" "}
              <span className="font-mono text-[12px] text-fg">{repo.clone_url}</span>.
            </p>
          )}
        </div>
      </Panel>

      <Panel title="Danger zone">
        <div className="px-5 py-4">
          {deleting ? (
            <Confirm
              word={repo.name}
              action="Delete repository"
              busy={busy === "delete"}
              onCancel={() => setDeleting(false)}
              onConfirm={async () => {
                const ok = await run("delete", () => codeApi.deleteRepo(repo.full_name));
                if (ok !== undefined) onDeleted();
              }}
            >
              Deletes <span className="font-mono text-fg">{repo.name}</span>, its history, changes, work items and previews
              from roll.{repo.github ? " The GitHub repository is left as it is." : " This can't be undone."}
            </Confirm>
          ) : (
            <div className="flex flex-wrap items-center justify-between gap-3">
              <p className="text-[13px] text-muted">Delete this repository from roll.</p>
              <button onClick={() => setDeleting(true)} className={btn}>
                Delete repository
              </button>
            </div>
          )}
        </div>
      </Panel>
    </div>
  );
}

/** The `[queue]` and `[main]` tables of roll.toml on the default branch, read-only. */
function QueueSettings({ repo, tick }: { repo: Repo; tick: number }) {
  const [queue, setQueue] = useState<Queue | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.queue(repo.full_name).then(
      (q) => alive && setQueue(q),
      () => alive && setQueue(null),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick]);

  const st = queue?.settings;
  const rows: [string, string][] = st
    ? [
        ["[queue] checks", st.checks ? st.checks.join(", ") || "none" : "every [checks.*]"],
        ["[queue] batch_size", String(st.batch_size)],
        ["[queue] timeout", `${st.timeout_s}s`],
        ["[queue] require_change_checks", String(st.require_change_checks)],
        ["change checks", st.change_checks.join(", ") || "none"],
        ["[main] auto_revert", String(st.auto_revert)],
      ]
    : [];
  return (
    <Panel title="roll.toml" aside={<span className="font-mono text-[11px] text-subtle">{repo.default_branch}</span>}>
      <div className="space-y-3 px-5 py-4">
        <p className="text-[12px] text-subtle">
          Queue and main-branch settings always come from <span className="font-mono">roll.toml</span> on the default branch,
          never from the change being landed, so a change can&apos;t loosen its own rules.
        </p>
        {st?.error && (
          <p className="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">
            Couldn&apos;t read it, so the defaults apply: {st.error}
          </p>
        )}
        {st ? (
          <dl className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-1.5 text-[12px]">
            {rows.map(([k, v]) => (
              <div key={k} className="contents">
                <dt className="font-mono text-subtle">{k}</dt>
                <dd className="font-mono">{v}</dd>
              </div>
            ))}
          </dl>
        ) : (
          <Connecting shape="lines" rows={2} label="Reading roll.toml…" />
        )}
      </div>
    </Panel>
  );
}

/** Bypasses, pauses and run approvals: who did what, newest first. Writers only. */
function AuditLog({ repo, tick }: { repo: Repo; tick: number }) {
  const [entries, setEntries] = useState<AuditEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.audit(repo.full_name).then(
      (a) => alive && (setEntries(a), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [repo.full_name, tick]);

  return (
    <Panel title="Audit log">
      {error ? (
        <p className="px-5 py-4 text-[12px] text-danger">{error}</p>
      ) : !entries ? (
        <div className="px-5 py-4 text-[12px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
      ) : entries.length === 0 ? (
        <p className="px-5 py-4 text-[12px] text-subtle">No bypasses, pauses, approvals or settings changes yet.</p>
      ) : (
        <ul className="max-h-80 overflow-y-auto">
          {entries.map((a) => (
            <li key={a.id} className="flex items-center gap-3 border-b border-line px-5 py-2 text-[13px] last:border-0">
              <span className="min-w-0 flex-1 truncate">
                <span className="font-mono text-[12px]">{a.actor}</span> <span className="text-muted">{auditLabel(a.action)}</span>
                {typeof a.detail.change === "string" && <span className="font-mono text-[11px] text-subtle"> · {a.detail.change}</span>}
              </span>
              <span className="shrink-0 text-[11px] text-subtle">{ago(a.at)}</span>
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

/** The checks the branch's head reported (statuses), to pick required ones from; none when that fails. */
function useReportedChecks(repo: string, branch: string): string[] {
  const [checks, setChecks] = useState<string[]>([]);
  useEffect(() => {
    let live = true;
    codeApi.statuses(repo, branch).then(
      (c) => live && setChecks([...new Set(c.statuses.map((s) => s.context))].sort()),
      () => live && setChecks([]),
    );
    return () => {
      live = false;
    };
  }, [repo, branch]);
  return checks;
}
