import { showNotice } from "@/lib/notice";
import { DotField, HorizonMark } from "@roll/brand";
import { Check, Copy, Eye, EyeOff, GitBranch, Moon, Play, Plus, Power, Trash2 } from "lucide-react";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  CU_STEPS,
  formatBytes,
  formatUsd,
  maskUri,
  type Branch,
  type BranchHistory,
  type Endpoint,
  type Health,
  type Project,
  type QueryOutput,
  type Usage,
} from "@/lib/roll-api";
import { AppShell } from "./app-shell";
import { ago, btn, Confirm, Connecting, input, Offline, pressable, primary, StaleNote, useCopy, AdminsOnly, adminsOnly } from "./ui";
import { formatTime, fromLocalInput, toLocalInput } from "./redis/shared";
import { useMarkActions } from "./mark-state";
import { confirmAction } from "@/components/confirm-dialog";
import { usePollLoop } from "@/lib/use-poll-loop";
import { useDraft } from "@/lib/drafts";
import { destructive, redactSql, toCsv } from "@/lib/sql-console";
import { PG_SNIPPET_LABEL, PG_SNIPPETS, pgSnippet, type PgSnippet } from "@/lib/pg-snippets";

const POLL_MS = 2500;

const SUSPEND_OPTIONS = [
  { label: "1 min", value: 60 },
  { label: "5 min", value: 300 },
  { label: "15 min", value: 900 },
  { label: "1 hour", value: 3600 },
  { label: "Never", value: 0 },
];

function StateDot({ state }: { state: Endpoint["state"] | undefined }) {
  const cls =
    state === "running" ? "bg-ok" : state === "starting" ? "bg-accent animate-pulse motion-reduce:animate-none" : "border border-line-2 bg-transparent";
  return <span className={`inline-block size-2 shrink-0 rounded-full ${cls}`} />;
}

export function Databases() {
  const { play, setState } = useMarkActions();
  const [health, setHealth] = useState<Health | null>(null);
  const [offline, setOffline] = useState<boolean | "admins">(false);
  const [projects, setProjects] = useState<Project[] | null>(null);
  // The project in the address (`?project=`), so a link to it (roll MCP's `roll_find` gives one)
  // opens it, and picking one keeps the address in step without a history entry each time.
  const navigate = useNavigate();
  const { project: linked, branch: linkedBranch } = useSearch({ strict: false }) as { project?: string; branch?: string };
  const [projectId, setProjectIdState] = useState<string | null>(linked ?? null);
  const setProjectId = (id: string | null) => {
    setProjectIdState(id);
    void navigate({ href: id ? `/dashboard/databases?project=${encodeURIComponent(id)}` : "/dashboard/databases", replace: true, resetScroll: false });
  };
  // A link may name a branch too (`&branch=`: a roll apps service's Data tab opens its environment's).
  const [branchId, setBranchId] = useState<string | null>(linkedBranch ?? null);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);

  const project = projects?.find((p) => p.id === projectId) ?? projects?.[0] ?? null;
  const branch = project?.branches.find((b) => b.id === branchId) ?? project?.branches[0] ?? null;

  const refresh = useCallback(async () => {
    try {
      const [h, ps] = await Promise.all([api.health(), api.projects()]);
      setHealth(h);
      setProjects(ps);
      setOffline(false);
    } catch (e) {
      setOffline(adminsOnly(e) ? "admins" : true);
    }
  }, []);

  usePollLoop(refresh, POLL_MS);

  const pid = project?.id;
  useEffect(() => {
    if (!pid) return;
    let alive = true;
    const load = () => api.usage(pid, 14).then((u) => alive && setUsage(u), () => {});
    load();
    const t = setInterval(load, POLL_MS * 4);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [pid]);

  /** Run a control-plane action with the logo reflecting progress. */
  const [deleting, setDeleting] = useState(false);
  const run = async (key: string, fn: () => Promise<unknown>) => {
    setBusy(key);
    setState("deploying");
    try {
      await fn();
      play([["success", 1400]]);
      await refresh();
    } catch (e) {
      // Said where the person is (the notice at the window's foot), not in a banner at the top
      // of a long page: Restore, Delete branch and Delete topic are far below it.
      showNotice({ text: e instanceof Error ? e.message : String(e), error: true });
      play([["error", 1600]]);
    } finally {
      setBusy(null);
    }
  };

  return (
    <AppShell
      crumb="Databases"
      actions={
        <button onClick={() => setCreating((c) => !c)} disabled={!!offline} className={primary}>
          <Plus className="size-3.5" /> New database
        </button>
      }
    >
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Databases</h1>
          <p className="mt-1 text-[13px] text-muted">
            Serverless Postgres — scales to zero, resizes live, branches in milliseconds.
          </p>
        </div>
        {health && (
          <p className="font-mono text-[11px] text-subtle">
            rolld {health.version} · proxy {health.proxy} · {health.host_cpus} vCPU host
          </p>
        )}
      </div>


      {creating && health && (
        <CreateDatabase
          health={health}
          busy={busy === "create"}
          onCancel={() => setCreating(false)}
          onCreate={(name, v) =>
            run("create", async () => {
              const p = await api.createProject(name, v);
              setProjectId(p.id);
              setBranchId(null);
              setCreating(false);
            })
          }
        />
      )}

      {offline && projects !== null && <StaleNote onRetry={() => void refresh()} />}
      {offline && projects === null ? (
        offline === "admins" ? <AdminsOnly what="Postgres" /> : <Offline />
      ) : projects === null ? (
        <Connecting shape="list" />
      ) : projects.length === 0 ? (
        <Empty onCreate={() => setCreating(true)} />
      ) : (
        project && (
          <>
            {projects.length > 1 && (
              <div className="mt-6 flex flex-wrap gap-1.5">
                {projects.map((p) => (
                  <button
                    key={p.id}
                    onClick={() => {
                      setProjectId(p.id);
                      setBranchId(null);
                      setUsage(null);
                    }}
                    className={`rounded-full border px-3 py-1 text-[12px] transition ${
                      p.id === project.id ? "border-line-2 bg-panel-2 text-fg" : "border-line text-muted hover:text-fg"
                    }`}
                  >
                    {p.name}
                  </button>
                ))}
              </div>
            )}

            <UsageStats project={project} usage={usage} />

            <div className="mt-4 grid gap-4 lg:grid-cols-5">
              <Branches
                project={project}
                selected={branch?.id ?? null}
                onSelect={setBranchId}
                busy={busy}
                run={run}
              />
              <UsageChart usage={usage} />
            </div>

            {branch && (
              <div className="mt-4 grid gap-4 lg:grid-cols-5">
                <SqlConsole key={branch.id} branch={branch} />
                <BranchSettings key={`s-${branch.id}`} project={project} branch={branch} busy={busy} run={run} cuHour={usage?.pricing.usd_per_cu_hour ?? null} />
              </div>
            )}

            <div className="mt-8 flex items-center justify-between border-t border-line pt-4 text-[12px] text-subtle">
              <span className="font-mono">
                {project.id} · postgres {project.pg_version} · {project.region}
              </span>
              <button className="inline-flex min-h-6 items-center gap-1.5 hover:text-danger" onClick={() => setDeleting(true)}>
                <Trash2 className="size-3.5" /> Delete database
              </button>
            </div>
            {deleting && (
              <div className="mt-3">
                <Confirm
                  word={project.name}
                  action="Delete database"
                  busy={busy === "delete-project"}
                  onCancel={() => setDeleting(false)}
                  onConfirm={() =>
                    void run("delete-project", async () => {
                      await api.deleteProject(project.id);
                      setDeleting(false);
                      setProjectId(null);
                    })
                  }
                >
                  Delete <span className="text-fg">{project.name}</span> and all {project.branches.length === 1 ? "of its data" : `${project.branches.length} of its branches`}? This can&apos;t be undone.
                </Confirm>
              </div>
            )}
          </>
        )
      )}
    </AppShell>
  );
}

function CreateDatabase({
  health,
  busy,
  onCreate,
  onCancel,
}: {
  health: Health;
  busy: boolean;
  onCreate: (name: string, version: number) => void;
  onCancel: () => void;
}) {
  const [name, setName] = useState("");
  const [version, setVersion] = useState(health.default_pg_version);
  return (
    <form
      className="rise mt-6 flex flex-wrap items-center gap-2 rounded-2xl border border-line bg-panel p-4"
      onSubmit={(e) => {
        e.preventDefault();
        if (name.trim()) onCreate(name.trim(), version);
      }}
    >
      <input
        autoFocus
        value={name}
        onChange={(e) => setName(e.target.value)}
        placeholder="Database name"
        className={`${input} min-w-0 flex-1`}
      />
      <select value={version} onChange={(e) => setVersion(Number(e.target.value))} aria-label="Postgres version" className={input}>
        {health.pg_versions.map((v) => (
          <option key={v} value={v}>
            Postgres {v}
          </option>
        ))}
      </select>
      <button type="submit" disabled={busy || !name.trim()} className={primary}>
        {busy ? <span className="shimmer">Creating…</span> : "Create"}
      </button>
      <button type="button" onClick={onCancel} className={btn}>
        Cancel
      </button>
    </form>
  );
}

function Empty({ onCreate }: { onCreate: () => void }) {
  return (
    <section className="relative isolate mt-6 overflow-hidden rounded-2xl border border-line bg-panel">
      <DotField spacing={18} radius={90} className="-z-10 text-fg" />
      <div className="flex flex-col items-start gap-3 p-8">
        <h2 className="text-[15px] font-medium">No databases yet</h2>
        <p className="max-w-md text-[13px] text-muted">
          Each database is real Postgres with a <span className="font-mono">main</span> branch. Computes start on the
          first connection and stop when idle, so an unused database costs only its storage.
        </p>
        <button onClick={onCreate} className={primary}>
          <Plus className="size-3.5" /> New database
        </button>
      </div>
    </section>
  );
}

function UsageStats({ project, usage }: { project: Project; usage: Usage | null }) {
  const running = project.branches.filter((b) => b.endpoint?.state === "running");
  const liveCu = running.reduce((s, b) => s + (b.endpoint?.cu ?? 0), 0);
  const savings =
    usage && usage.always_on_month_usd > 0 ? 1 - usage.projected_month_usd / usage.always_on_month_usd : null;
  const stats = [
    {
      label: "Compute now",
      value: `${liveCu.toFixed(2)} CU`,
      hint: `${running.length} of ${project.branches.length} computes awake`,
    },
    {
      label: "Compute · 14d",
      value: usage ? `${usage.compute.cu_hours.toFixed(2)} CU-h` : "—",
      hint: usage ? formatUsd(usage.compute.usd) : " ",
    },
    {
      label: "Storage",
      value: usage ? formatBytes(usage.storage.current_bytes) : "—",
      hint: usage ? `${formatUsd(usage.pricing.usd_per_gb_month)} per GB-month` : " ",
    },
    {
      label: "Cost · projected this month",
      value: usage ? formatUsd(usage.projected_month_usd) : "—",
      hint:
        savings != null ? `${Math.round(savings * 100)}% below always-on (${formatUsd(usage!.always_on_month_usd)})` : " ",
      accent: true,
    },
  ];
  return (
    <div className="mt-6 grid grid-cols-2 gap-px overflow-hidden rounded-2xl border border-line bg-line lg:grid-cols-4">
      {stats.map((s) => (
        <div key={s.label} className="bg-panel p-5">
          <p className="text-[12px] text-subtle">{s.label}</p>
          <p className="mt-2 text-2xl font-semibold tracking-[-0.03em] tabular-nums">{s.value}</p>
          <p title={typeof s.hint === "string" ? s.hint : undefined} className={`mt-1 text-[12px] text-pretty sm:truncate ${s.accent ? "text-ok" : "text-muted"}`}>{s.hint}</p>
        </div>
      ))}
    </div>
  );
}

function UsageChart({ usage }: { usage: Usage | null }) {
  const max = Math.max(0.0001, ...(usage?.daily.map((d) => d.cu_hours) ?? [0]));
  return (
    <section className="flex min-w-0 flex-col rounded-2xl border border-line bg-panel lg:col-span-2">
      <div className="flex items-baseline justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">Compute usage</h2>
        <span className="font-mono text-[11px] text-subtle">CU-hours / day</span>
      </div>
      <div className="flex flex-1 items-end gap-1 px-5 pt-6 pb-3" style={{ minHeight: 180 }}>
        {(usage?.daily ?? Array.from({ length: 14 }, (_, i) => ({ day: i, cu_hours: 0 }))).map((d) => (
          <div key={d.day} className="group relative flex h-36 flex-1 items-end">
            <div
              className="w-full rounded-sm bg-fg/15 transition-[height] duration-300 group-hover:bg-accent"
              style={{ height: `${Math.max(2, (d.cu_hours / max) * 100)}%` }}
            />
            <span className="pointer-events-none absolute -top-6 left-1/2 hidden -translate-x-1/2 rounded border border-line bg-panel-2 px-1.5 py-0.5 font-mono text-[10px] whitespace-nowrap group-hover:block">
              {d.cu_hours.toFixed(3)}
            </span>
          </div>
        ))}
      </div>
      <p className="border-t border-line px-5 py-3 text-[12px] text-subtle">
        {usage
          ? `${formatUsd(usage.pricing.usd_per_cu_hour)} per CU-hour, while it runs · 1 CU = 1 vCPU + 4 GiB`
          : " "}
      </p>
    </section>
  );
}

function Branches({
  project,
  selected,
  onSelect,
  busy,
  run,
}: {
  project: Project;
  selected: string | null;
  onSelect: (id: string) => void;
  busy: string | null;
  run: (key: string, fn: () => Promise<unknown>) => Promise<void>;
}) {
  const [name, setName] = useState("");
  const [from, setFrom] = useState("main");
  const byId = useMemo(() => new Map(project.branches.map((b) => [b.id, b])), [project.branches]);

  return (
    <section className="min-w-0 rounded-2xl border border-line bg-panel lg:col-span-3">
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">Branches</h2>
        <span className="text-[12px] text-subtle">{project.branches.length}</span>
      </div>
      <ul>
        {project.branches.map((b) => {
          const ep = b.endpoint;
          const parent = b.parent_id ? byId.get(b.parent_id)?.name : null;
          const active = b.id === selected;
          return (
            <li
              key={b.id}
              {...pressable(() => onSelect(b.id))}
              className={`rise flex cursor-pointer items-center gap-3 border-b border-line px-5 py-3 transition last:border-0 ${
                active ? "bg-panel-2" : "hover:bg-panel-2/60"
              }`}
            >
              <StateDot state={ep?.state} />
              <div className="min-w-0 flex-1">
                <p className="flex items-center gap-1.5 truncate text-[13px]">
                  {b.name}
                  {parent && (
                    <span className="flex items-center gap-1 text-[11px] text-subtle">
                      <GitBranch className="size-3.5" /> {parent}
                    </span>
                  )}
                </p>
                <p className="font-mono text-[11px] text-subtle">
                  {ep?.id} · {formatBytes(b.storage_bytes)} · {ep?.connections ?? 0} conn
                </p>
              </div>
              {ep && <CuMeter ep={ep} />}
              <span className="w-20 text-right text-[12px] text-subtle">
                {ep?.state === "starting" ? (
                  <span className="shimmer">starting</span>
                ) : ep?.state === "running" ? (
                  "running"
                ) : (
                  "idle"
                )}
              </span>
              {ep && (
                <button
                  title={ep.state === "suspended" ? "Start compute" : "Suspend compute"}
                  disabled={busy !== null || ep.state === "starting"}
                  onClick={(e) => {
                    e.stopPropagation();
                    run(`ep-${ep.id}`, () => (ep.state === "suspended" ? api.start(ep.id) : api.suspend(ep.id)));
                  }}
                  className="rounded-md p-1.5 text-subtle transition hover:bg-panel hover:text-fg disabled:opacity-40"
                >
                  {busy === `ep-${ep.id}` ? (
                    <HorizonMark state="thinking" size={14} interactive={false} />
                  ) : ep.state === "suspended" ? (
                    <Power className="size-3.5" />
                  ) : (
                    <Moon className="size-3.5" />
                  )}
                </button>
              )}
            </li>
          );
        })}
      </ul>
      <form
        className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (!name.trim()) return;
          run("branch", async () => {
            await api.createBranch(project.id, name.trim(), from);
            setName("");
          });
        }}
      >
        <GitBranch className="size-3.5 text-subtle" />
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="new-branch"
          className={`${input} min-w-0 flex-1 font-mono text-[12px]`}
        />
        <span className="text-[12px] text-subtle">from</span>
        <select value={from} onChange={(e) => setFrom(e.target.value)} aria-label="Branch from" className={`${input} text-[12px]`}>
          {project.branches.map((b) => (
            <option key={b.id} value={b.name}>
              {b.name}
            </option>
          ))}
        </select>
        <button type="submit" disabled={busy !== null || !name.trim()} className={btn}>
          {busy === "branch" ? <span className="shimmer">Branching…</span> : "Branch"}
        </button>
      </form>
    </section>
  );
}

/** Live compute size within the autoscaling range. */
function CuMeter({ ep }: { ep: Endpoint }) {
  const on = ep.state === "running";
  const pct = on ? Math.min(100, (ep.cu / ep.max_cu) * 100) : 0;
  return (
    <div className="hidden w-28 sm:block" title={`${ep.min_cu}–${ep.max_cu} CU`}>
      <div className="flex justify-between font-mono text-[10px] text-subtle">
        <span className={on ? "text-fg" : ""}>{on ? `${ep.cu} CU` : "0 CU"}</span>
        <span>{ep.max_cu}</span>
      </div>
      <div className="mt-1 h-1 overflow-hidden rounded-full bg-line">
        <div className="h-full rounded-full bg-accent transition-[width] duration-500" style={{ width: `${pct}%` }} />
      </div>
    </div>
  );
}

function BranchSettings({
  project,
  branch,
  busy,
  run,
  cuHour,
}: {
  project: Project;
  branch: Branch;
  busy: string | null;
  run: (key: string, fn: () => Promise<unknown>) => Promise<void>;
  /** The server's price of a CU-hour (its config), once usage is read. */
  cuHour: number | null;
}) {
  const ep = branch.endpoint;
  const { copied, copy } = useCopy();
  const [reveal, setReveal] = useState(false);
  const [tool, setTool] = useState<PgSnippet>("psql");
  const [min, setMin] = useState(ep?.min_cu ?? 0.25);
  const [max, setMax] = useState(ep?.max_cu ?? 2);
  const [suspend, setSuspend] = useState(ep?.suspend_timeout_s ?? 300);
  const dirty = ep && (min !== ep.min_cu || max !== ep.max_cu || suspend !== ep.suspend_timeout_s);
  // Where the project's superuser doesn't sign in from outside (roll's hosted fleet), the branch's own role's.
  const own = project.tenant_superuser === false;
  const uri = (own ? branch.app_connection_uri : branch.connection_uri) ?? "";
  const suspendOptions = SUSPEND_OPTIONS.some((o) => o.value === suspend)
    ? SUSPEND_OPTIONS
    : [...SUSPEND_OPTIONS, { label: `${suspend}s`, value: suspend }];

  return (
    <section className="flex min-w-0 flex-col rounded-2xl border border-line bg-panel lg:col-span-2">
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">
          <span className="font-mono">{branch.name}</span>
        </h2>
        <span className="text-[12px] text-subtle">created {ago(branch.created_at)}</span>
      </div>

      <div className="space-y-2 px-5 py-4">
        <p className="text-[12px] text-subtle">Connection string</p>
        {own && !uri ? (
          <div className="flex items-center justify-between gap-3 rounded-lg border border-line bg-bg px-2.5 py-2">
            <span className="text-[11px] text-subtle">Code connects as the branch's own role.</span>
            <button disabled={busy !== null} onClick={() => run("app-role", () => api.appRole(project.id, branch.id))} className={btn}>
              Make its role
            </button>
          </div>
        ) : (
          <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-2.5 py-2">
            <code title={reveal ? uri : maskUri(uri)} className="min-w-0 flex-1 truncate font-mono text-[11px]">{reveal ? uri : maskUri(uri)}</code>
            <button onClick={() => setReveal((r) => !r)} className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg" title={reveal ? "Hide the password" : "Show the password"} aria-label={reveal ? "Hide the password" : "Show the password"} aria-pressed={reveal}>
              {reveal ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
            </button>
            <button onClick={() => copy("uri", uri)} className="inline-flex min-h-6 min-w-6 shrink-0 items-center justify-center text-subtle hover:text-fg" title="Copy the connection string" aria-label="Copy the connection string">
              {copied === "uri" ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
            </button>
          </div>
        )}
        <p className="text-[11px] text-subtle">
          Works with psql, any driver or ORM. The compute wakes on connect.
          {own ? " It signs in as the branch's own role: it owns the database, but isn't the superuser." : ""}
        </p>
        {uri && (
          // From code (Neon's Connect): the tool's lines with the URI in them, its password shown
          // only when revealed above, copied whole.
          <div className="space-y-1.5 pt-1">
            <div className="flex flex-wrap items-center gap-1">
              {PG_SNIPPETS.map((k) => (
                <button key={k} type="button" aria-pressed={tool === k} onClick={() => setTool(k)} className={`inline-flex min-h-6 items-center rounded px-1.5 text-[11px] ${tool === k ? "bg-fg/[0.07] text-fg" : "text-subtle hover:text-fg"}`}>
                  {PG_SNIPPET_LABEL[k]}
                </button>
              ))}
            </div>
            <div className="relative">
              <pre aria-label={`Connect from ${PG_SNIPPET_LABEL[tool]}`} className="max-h-48 overflow-auto rounded-lg border border-line bg-bg px-2.5 py-2 pr-9 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere] text-muted">
                {pgSnippet(tool, reveal ? uri : maskUri(uri))}
              </pre>
              <button type="button" onClick={() => copy(`snippet:${tool}`, pgSnippet(tool, uri))} aria-label={`Copy the ${PG_SNIPPET_LABEL[tool]} lines`} title="Copy" className="absolute top-1.5 right-1.5 inline-flex min-h-6 min-w-6 items-center justify-center text-subtle hover:text-fg">
                {copied === `snippet:${tool}` ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
              </button>
            </div>
            <button type="button" onClick={() => copy("env", `DATABASE_URL=${uri}\n`)} className={btn}>
              {copied === "env" ? "Copied .env" : "Copy as .env"}
            </button>
          </div>
        )}
      </div>

      {ep && (
        <div className="space-y-3 border-t border-line px-5 py-4">
          <p className="text-[12px] text-subtle">Autoscaling</p>
          <div className="grid grid-cols-3 gap-2">
            <label className="space-y-1">
              <span className="block text-[11px] text-subtle">Min CU</span>
              <select value={min} onChange={(e) => setMin(Number(e.target.value))} className={`${input} w-full`}>
                {CU_STEPS.filter((s) => s <= max).map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              <span className="block text-[11px] text-subtle">Max CU</span>
              <select value={max} onChange={(e) => setMax(Number(e.target.value))} className={`${input} w-full`}>
                {CU_STEPS.filter((s) => s >= min).map((s) => (
                  <option key={s} value={s}>
                    {s}
                  </option>
                ))}
              </select>
            </label>
            <label className="space-y-1">
              <span className="block text-[11px] text-subtle">Suspend after</span>
              <select value={suspend} onChange={(e) => setSuspend(Number(e.target.value))} className={`${input} w-full`}>
                {suspendOptions.map((o) => (
                  <option key={o.value} value={o.value}>
                    {o.label}
                  </option>
                ))}
              </select>
            </label>
          </div>
          <div className="flex items-center justify-between">
            <span className="text-[11px] text-subtle">
              {cuHour != null ? `up to ${formatUsd(max * 730 * cuHour)}/mo at max, ` : ""}
              {suspend === 0 ? "always on" : "$0 while idle"}
            </span>
            <button
              disabled={!dirty || busy !== null}
              onClick={() =>
                run("settings", () =>
                  api.updateEndpoint(ep.id, { min_cu: min, max_cu: max, suspend_timeout_s: suspend }),
                )
              }
              className={btn}
            >
              Save
            </button>
          </div>
        </div>
      )}

      <BranchRewind project={project} branch={branch} busy={busy} run={run} />

      {branch.parent_id && (
        <div className="mt-auto border-t border-line px-5 py-3">
          <button
            disabled={busy !== null}
            onClick={async () => {
              if (await confirmAction(`Delete branch ${branch.name}? Its data goes with it.`, { word: branch.name })) void run("delete-branch", () => api.deleteBranch(project.id, branch.id));
            }}
            className="inline-flex min-h-6 items-center gap-1.5 text-[12px] text-subtle hover:text-danger"
          >
            <Trash2 className="size-3.5" /> Delete branch
          </button>
        </div>
      )}
    </section>
  );
}

/** Rows a result shows: past this, it says how many there are. */
const SHOWN_ROWS = 200;

/**
 * A branch back to a moment, or to its parent as it is now (Neon's Restore and Reset from parent),
 * both in place: the same endpoint and connection string. A restore keeps what the branch held as a
 * branch of its own; both ask for the branch's name.
 */
function BranchRewind({ project, branch, busy, run }: { project: Project; branch: Branch; busy: string | null; run: (key: string, fn: () => Promise<unknown>) => Promise<void> }) {
  const [history, setHistory] = useState<BranchHistory | null>(null);
  const [at, setAt] = useState<number | null>(null);
  const [confirming, setConfirming] = useState<"restore" | "reset" | null>(null);
  const [kept, setKept] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.history(project.id, branch.id).then(
      (h) => {
        if (!live) return;
        setHistory(h);
        if (h.start != null && h.end != null) setAt(Math.max(h.start, h.end - 900));
      },
      () => live && setHistory(null),
    );
    return () => {
      live = false;
    };
  }, [project.id, branch.id]);
  const parent = project.branches.find((b) => b.id === branch.parent_id);
  const reach = history?.start != null && history.end != null ? { start: history.start, end: history.end } : null;
  if (!reach && !parent) return null;
  const valid = reach && at != null && at >= reach.start && at <= reach.end;
  return (
    <div className="space-y-3 border-t border-line px-5 py-4">
      <p className="text-[12px] text-subtle">Restore</p>
      {reach ? (
        <div className="space-y-2">
          <input
            type="datetime-local"
            step={1}
            aria-label="Restore to"
            value={at != null ? toLocalInput(at) : ""}
            min={toLocalInput(reach.start)}
            max={toLocalInput(reach.end)}
            onChange={(e) => setAt(fromLocalInput(e.target.value))}
            className={`${input} w-full font-mono text-[12px]`}
          />
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-[11px] text-subtle">
              {formatTime(reach.start)} → {formatTime(reach.end)}
            </span>
            <button disabled={!valid || busy !== null} onClick={() => setConfirming("restore")} className={btn}>
              Review restore
            </button>
          </div>
        </div>
      ) : (
        <p className="text-[11px] text-subtle">Nothing to restore to yet: its history starts with its first writes.</p>
      )}
      {parent && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-[11px] text-subtle">
            Or back to <span className="font-mono">{parent.name}</span> as it is now.
          </span>
          <button disabled={busy !== null} onClick={() => setConfirming("reset")} className={btn}>
            Reset from parent
          </button>
        </div>
      )}
      {confirming && (
        <Confirm
          word={branch.name}
          action={confirming === "restore" ? "Restore" : "Reset"}
          busy={busy === "restore" || busy === "reset"}
          onCancel={() => setConfirming(null)}
          onConfirm={() =>
            void run(confirming, async () => {
              if (confirming === "restore" && at != null) setKept((await api.restore(project.id, branch.id, at)).backup_branch.name);
              else await api.reset(project.id, branch.id);
              setConfirming(null);
            })
          }
        >
          {confirming === "restore" ? (
            <>
              Restore <span className="font-mono text-fg">{branch.name}</span> to <span className="font-mono text-fg">{at != null ? formatTime(at) : ""}</span>? Every write after it is replaced; what the branch holds now is kept as a branch of its own. Connections are dropped and reconnect.
            </>
          ) : (
            <>
              Reset <span className="font-mono text-fg">{branch.name}</span> to <span className="font-mono text-fg">{parent?.name}</span> as it is now? Everything written on it since it branched is gone. Connections are dropped and reconnect.
            </>
          )}
        </Confirm>
      )}
      {kept && (
        <p className="rise text-[11px] text-muted">
          Restored. What it held is the branch <span className="font-mono text-fg">{kept}</span>.
        </p>
      )}
    </div>
  );
}

const EXAMPLES = [
  "select now(), version();",
  "select relname, n_live_tup from pg_stat_user_tables order by 2 desc limit 10;",
  "select pg_size_pretty(pg_database_size(current_database()));",
];

const HISTORY_MAX = 20;
const historyKey = (project: string) => `roll.sql.history.${project}`;

function SqlConsole({ branch }: { branch: Branch }) {
  const { setState, play } = useMarkActions();
  // What's typed outlives a visit elsewhere and a branch switch (lib/drafts.ts), per project.
  const [sql, setSql] = useDraft(`sql:${branch.project_id}`, () => EXAMPLES[0]);
  // What ran here before, newest first, per project in this browser: never a password (redactSql).
  const [history, setHistory] = useState<string[]>([]);
  useEffect(() => {
    try {
      const h = JSON.parse(localStorage.getItem(historyKey(branch.project_id)) ?? "[]");
      if (Array.isArray(h)) setHistory(h.filter((x): x is string => typeof x === "string").slice(0, HISTORY_MAX));
    } catch {}
  }, [branch.project_id]);
  const remember = (text: string) =>
    setHistory((h) => {
      const t = redactSql(text.trim());
      const next = [t, ...h.filter((x) => x !== t)].slice(0, HISTORY_MAX);
      try {
        localStorage.setItem(historyKey(branch.project_id), JSON.stringify(next));
      } catch {}
      return next;
    });
  const [running, setRunning] = useState(false);
  const [out, setOut] = useState<QueryOutput | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const ref = useRef<HTMLTextAreaElement>(null);
  const ep = branch.endpoint;

  const exec = async () => {
    if (!ep || running || !sql.trim()) return;
    // What can't be taken back asks first (Supabase's SQL editor): a drop, a truncate, a delete or
    // update of every row.
    const harm = destructive(sql);
    if (harm.length && !(await confirmAction(`Run it? This query ${harm.join(", ")} on ${branch.name}, and it can't be undone (a restore point can bring the branch back).`, { action: "Run", danger: true }))) return;
    remember(sql);
    setRunning(true);
    setErr(null);
    setState("thinking");
    try {
      setOut(await api.query(ep.id, sql));
      play([["success", 1200]]);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
      setOut(null);
      play([["error", 1400]]);
    } finally {
      setRunning(false);
    }
  };

  const last = out?.results.findLast((r) => r.columns.length > 0) ?? null;

  return (
    <section className="flex min-w-0 flex-col rounded-2xl border border-line bg-panel lg:col-span-3">
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">SQL</h2>
        <div className="flex items-center gap-1">
          {history.length > 0 && (
            <select
              aria-label="Run before"
              value=""
              onChange={(e) => {
                if (e.target.value) setSql(e.target.value);
                ref.current?.focus();
              }}
              className="h-6 max-w-40 rounded border border-line bg-panel px-1 font-mono text-[11px] text-subtle outline-none hover:text-fg"
            >
              <option value="">History</option>
              {history.map((h) => (
                <option key={h} value={h}>
                  {h.replace(/\s+/g, " ").slice(0, 80)}
                </option>
              ))}
            </select>
          )}
          {EXAMPLES.slice(1).map((e, i) => (
            <button key={e} onClick={() => setSql(e)} className="inline-flex min-h-6 items-center rounded px-1.5 font-mono text-[11px] text-subtle hover:text-fg">
              {["tables", "size"][i]}
            </button>
          ))}
        </div>
      </div>
      <div className="relative">
        <textarea
          ref={ref}
          value={sql}
          aria-label="SQL"
          spellCheck={false}
          onChange={(e) => setSql(e.target.value)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
              e.preventDefault();
              exec();
            }
          }}
          rows={4}
          className="block w-full resize-y bg-transparent px-5 py-4 font-mono text-[12px] leading-relaxed outline-none"
        />
        <button onClick={exec} disabled={running || !ep} className={`${primary} absolute right-4 bottom-3`}>
          {running ? (
            <>
              <HorizonMark state="thinking" size={14} interactive={false} /> Running
            </>
          ) : (
            <>
              <Play className="size-3.5" /> Run <kbd className="font-mono text-[10px] opacity-60">⌘↵</kbd>
            </>
          )}
        </button>
      </div>
      <div className="min-h-24 border-t border-line">
        {running && ep?.state === "suspended" && (
          <p className="px-5 py-3 text-[12px] text-subtle">
            <span className="shimmer">Waking compute from zero…</span>
          </p>
        )}
        {err && <p className="rise px-5 py-3 font-mono text-[12px] text-danger">{err}</p>}
        {out && (
          <div className="rise">
            {out.notices?.map((n, i) => (
              <p key={i} className="border-b border-line px-5 py-2 text-[12px] leading-relaxed text-muted">
                {n}
              </p>
            ))}
            {last ? (
              <div className="max-h-72 overflow-auto">
                <table className="w-full text-left font-mono text-[11px]">
                  <thead className="sticky top-0 bg-panel">
                    <tr>
                      {last.columns.map((c, i) => (
                        <th key={i} className="border-b border-line px-5 py-2 font-medium text-muted">
                          {c}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {last.rows.slice(0, SHOWN_ROWS).map((r, i) => (
                      <tr key={i} className="border-b border-line last:border-0">
                        {r.map((v, j) => (
                          <td key={j} title={v ?? undefined} className="max-w-xs truncate px-5 py-1.5">
                            {v ?? <span className="text-subtle">null</span>}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : null}
            {last && last.rows.length > 0 && (
              <div className="flex items-center justify-end border-t border-line px-5 py-1.5">
                <button
                  type="button"
                  onClick={() => {
                    // Every row the query answered, not only those shown.
                    const url = URL.createObjectURL(new Blob([toCsv(last.columns, last.rows)], { type: "text/csv" }));
                    const a = document.createElement("a");
                    a.href = url;
                    a.download = `${branch.name}-query.csv`;
                    a.click();
                    setTimeout(() => URL.revokeObjectURL(url), 1000);
                  }}
                  className="text-[11.5px] text-subtle hover:text-fg"
                >
                  Download {last.rows.length.toLocaleString()} {last.rows.length === 1 ? "row" : "rows"} as CSV
                </button>
              </div>
            )}
            {last && last.rows.length > SHOWN_ROWS && (
              <p className="border-t border-line px-5 py-2 text-[11px] text-muted">
                Showing the first {SHOWN_ROWS} of {last.rows.length.toLocaleString()} rows: add a <span className="font-mono">limit</span> or a <span className="font-mono">where</span> to see others.
              </p>
            )}
            {out.results.filter((r) => r.columns.length > 0).length > 1 && <p className="border-t border-line px-5 py-2 text-[11px] text-subtle">The last statement's rows; the others' counts below.</p>}
            <p className="px-5 py-2 text-[11px] text-subtle">
              {out.results.map((r) => `${r.affected} row${r.affected === 1 ? "" : "s"}`).join(" · ") || "ok"} ·{" "}
              {out.took_ms} ms
              {out.ran_as ? (
                <>
                  {" "}
                  · as <span className="font-mono">{out.ran_as}</span>, the branch's own role
                </>
              ) : null}
            </p>
          </div>
        )}
      </div>
    </section>
  );
}
