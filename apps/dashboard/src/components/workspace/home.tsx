import { ArrowUpRight, KeyRound } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { allFindings, deletedProjects, recoverEnvironment, recoverProject, type DeletedProject, type ProjectFindings } from "@/lib/secrets-api";
import { KIND_LABEL, monthOf, projectMonth, resourceKey, usd } from "@/lib/workspace-resources";
import { loadWorkspace, spendOf, useWorkspace } from "@/lib/workspace-store";
import { AppShell } from "../app-shell";
import { Loaded, LoadFailed, Skeleton, SkeletonCards } from "../loading";
import { KindTile } from "./kind";
import { openNewProject } from "./new-project";
import { ProjectIcon } from "./project-icon";

/** `/dashboard`: every project at a glance, this month's spend, and what's in no project yet. */
export function Home() {
  const ws = useWorkspace();
  const month = monthOf(new Date());
  const total = spendOf(ws, ws.projects.flatMap((p) => p.resources));
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const loose = [...ws.inventory.values()].filter((v) => !placed.has(resourceKey(v)));
  const ready = ws.status !== "loading";
  // Figures only from projects that loaded: nothing is "$0.00" when the read failed.
  const known = ws.status === "ready";

  return (
    <AppShell crumb="Home">
      <section>
        <h1 className="text-[20px] font-semibold tracking-[-0.045em]">Projects</h1>
        <p className="mt-0.5 text-[12.5px] text-muted">Each project groups its services, databases, caches, streams and buckets on one canvas.</p>
        {ws.status === "error" ? (
          <LoadFailed what="Projects" error={ws.error ?? "unknown error"} onRetry={() => void loadWorkspace()} className="mt-4" />
        ) : (
        <Loaded ready={ready} skeleton={<SkeletonCards count={3} />} className="mt-4">
          <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
            {ws.projects.map((p) => {
              const s = spendOf(ws, p.resources);
              // What's failing in it (a crash loop, a failed deploy, a database down): seen before opening it.
              const failing = p.resources.filter((r) => ws.inventory.get(resourceKey(r))?.state === "failed").length;
              // Services with changes waiting for a redeploy (Railway's staged changes).
              const changes = p.resources.reduce((n, r) => n + (ws.inventory.get(resourceKey(r))?.toDeploy?.length ?? 0), 0);
              return (
                <Link
                  key={p.id}
                  href={`/dashboard/projects/${p.id}`}
                  className="group rounded-xl border border-line-2 bg-sheet p-3 shadow-card inset-shadow-highlight transition-[border-color,box-shadow] duration-150 hover:border-line-3 hover:shadow-card-hover"
                >
                  <div className="flex items-center gap-2.5">
                    <ProjectIcon project={p} className="size-8" />
                    <div className="min-w-0 flex-1 leading-tight">
                      <div title={p.name} className="truncate text-[13px] font-semibold tracking-[-0.015em]">{p.name}</div>
                      <div className={`truncate text-subtle ${p.description ? "text-[11px]" : "font-mono text-[10.5px]"}`}>
                        {p.description || `${p.resources.length} ${p.resources.length === 1 ? "resource" : "resources"}`}
                      </div>
                    </div>
                    <ArrowUpRight className="size-3.5 text-subtle transition-colors group-hover:text-fg" />
                  </div>
                  <div className="mt-3 flex flex-wrap gap-1">
                    {p.resources.slice(0, 6).map((r) => (
                      <span key={resourceKey(r)} className="flex items-center gap-1 rounded-md border border-line px-1.5 py-0.5 text-[10.5px] text-muted">
                        {KIND_LABEL[r.kind]}
                      </span>
                    ))}
                  </div>
                  {failing > 0 && (
                    <div className="mt-2 flex items-center gap-1.5 text-[11.5px] text-danger">
                      <i className="size-1.5 rounded-full bg-danger" />
                      {failing} {failing === 1 ? "needs" : "need"} attention
                    </div>
                  )}
                  {changes > 0 && (
                    <div className="mt-2 flex items-center gap-1.5 text-[11.5px] text-accent">
                      <i className="size-1.5 rounded-full bg-accent" />
                      {changes} {changes === 1 ? "change" : "changes"} to deploy
                    </div>
                  )}
                  <div className="mt-3 flex justify-between border-t border-line pt-2 font-mono text-[11px] text-subtle">
                    <span>{usd(s.usd)} so far</span>
                    <span>≈ {usd(projectMonth(s.usd, month))}</span>
                  </div>
                </Link>
              );
            })}
            {ws.status === "ready" && !ws.projects.length && (
              <button
                onClick={openNewProject}
                className="rounded-xl border border-dashed border-line-2 p-4 text-left text-[12.5px] text-muted transition-colors hover:border-line-3 hover:text-fg"
              >
                <b className="block font-medium text-fg">Make your first project</b>
                Pick a name and an icon, and what it starts with.
              </button>
            )}
          </div>
        </Loaded>
        )}
      </section>

      <section id="usage" className="mt-10 scroll-mt-16">
        <h2 className="text-[15px] font-semibold tracking-[-0.03em]">{month.label}</h2>
        <div className="mt-3 grid grid-cols-3 gap-2.5">
          <Stat label="So far" value={known ? usd(total.usd) : ready ? "—" : false} note={`day ${month.elapsed} of ${month.days}`} />
          <Stat label="Projected" value={known ? `≈ ${usd(projectMonth(total.usd, month))}` : ready ? "—" : false} note={`by ${month.end}, at this rate`} />
          <Stat label="Projects" value={known ? String(ws.projects.length) : ready ? "—" : false} note={known ? `${placed.size} resources` : "\u00a0"} />
        </div>
        {ws.projects.length > 0 && (
          <div className="mt-3 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight">
            <div className="flex px-3 py-2 text-[11px] font-medium text-subtle">
              <span className="flex-1">Project</span>
              <span className="w-24 text-right">so far</span>
              <span className="w-24 text-right">projected</span>
            </div>
            {ws.projects.map((p) => {
              const s = spendOf(ws, p.resources);
              return (
                <div key={p.id} className="flex items-center border-t border-line px-3 py-2 text-[12.5px]">
                  <span title={p.name} className="flex-1 truncate">{p.name}</span>
                  <span className="w-24 text-right font-mono text-[12px]">{s.pending && !s.usd ? "…" : usd(s.usd)}</span>
                  <span className="w-24 text-right font-mono text-[12px] text-subtle">{usd(projectMonth(s.usd, month))}</span>
                </div>
              );
            })}
          </div>
        )}
      </section>

      {loose.length > 0 && (
        <section className="mt-10">
          <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Not in a project</h2>
          <p className="mt-0.5 text-[12.5px] text-muted">Add these to a project from its canvas (Add, then pick one).</p>
          <div className="mt-3 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight">
            {loose.map((v) => (
              <Link key={resourceKey(v)} href={v.href} className="flex items-center gap-2.5 border-t border-line px-3 py-2 first:border-t-0 hover:bg-white/[0.02]">
                <KindTile kind={v.kind} />
                <span className="min-w-0 flex-1 leading-tight">
                  <span title={v.name} className="block truncate text-[12.5px] font-medium">{v.name}</span>
                  <span title={v.sub} className="block truncate font-mono text-[10.5px] text-subtle">{v.sub}</span>
                </span>
                <span className="text-[11px] text-muted">{KIND_LABEL[v.kind]}</span>
              </Link>
            ))}
          </div>
        </section>
      )}

      {/* Found after the page shows (nothing when none), so below everything that's already there. */}
      <SecretsToFix />
      <RecentlyDeleted />
    </AppShell>
  );
}

/** `value` false while the workspace loads: a placeholder of the number's height. */
function Stat({ label, value, note }: { label: string; value: string | false; note: string }) {
  return (
    <div className="rounded-xl border border-line-2 bg-sheet px-3 py-2.5 inset-shadow-highlight">
      <div className="text-[11px] text-subtle">{label}</div>
      <div className="mt-0.5 flex h-[27px] items-center font-mono text-[18px] font-semibold tracking-[-0.04em]">{value === false ? <Skeleton className="h-4 w-16" /> : value}</div>
      <div className="font-mono text-[10.5px] text-subtle">{note}</div>
    </div>
  );
}

const SERIOUS = new Set(["decoy_used", "expired", "missing", "exposed", "public"]);

/** Secrets that need fixing now (expired, missing, exposed), in every project: nothing when none. */
function SecretsToFix() {
  const [projects, setProjects] = useState<ProjectFindings[]>([]);
  useEffect(() => {
    let live = true;
    allFindings().then(
      (all) => live && setProjects(all.map((p) => ({ ...p, findings: p.findings.filter((f) => SERIOUS.has(f.issue)) })).filter((p) => p.findings.length)),
      () => live && setProjects([]),
    );
    return () => {
      live = false;
    };
  }, []);
  if (!projects.length) return null;
  return (
    <section className="arrive mt-10">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Secrets to fix</h2>
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-panel">
        {projects.map((p) =>
          p.findings.slice(0, 5).map((f) => (
            <Link
              key={`${p.project}/${f.environment}/${f.path}/${f.key}/${f.issue}`}
              href={`/dashboard/projects/${p.project}/secrets?view=health`}
              className="flex items-center gap-3 px-3 py-2 text-[12.5px] transition-colors hover:bg-fg/[0.03]"
            >
              <KeyRound className="size-3.5 text-muted" />
              <span className="text-fg">{p.project_name}</span>
              <span className="font-mono text-muted">{f.key}</span>
              <span className="text-subtle">{f.environment}</span>
              <span className="ml-auto text-[11.5px] text-danger">
                {f.detail.startsWith(f.issue) ? f.detail : `${f.issue}: ${f.detail}`}
              </span>
            </Link>
          )),
        )}
      </div>
    </section>
  );
}

/** One row of "Recently deleted": a project, or an environment of one. */
const deletedKey = (d: DeletedProject) => (d.environment ? `${d.project}/${d.environment}` : d.project);

/** Deleted projects and environments whose secrets are still recoverable (roll secrets' window): nothing when none. */
function RecentlyDeleted() {
  const [deleted, setDeleted] = useState<DeletedProject[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    deletedProjects().then(
      (all) => live && setDeleted(all),
      () => live && setDeleted([]),
    );
    return () => {
      live = false;
    };
  }, []);
  if (!deleted.length) return null;
  const recover = async (p: DeletedProject) => {
    setBusy(deletedKey(p));
    setError(null);
    try {
      if (p.environment) await recoverEnvironment(p.project, p.environment);
      else await recoverProject(p.project);
      setDeleted((all) => all.filter((d) => deletedKey(d) !== deletedKey(p)));
      if (!p.environment) await loadWorkspace();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };
  return (
    <section className="arrive mt-10">
      <h2 className="text-[15px] font-semibold tracking-[-0.03em]">Recently deleted</h2>
      <p className="mt-0.5 text-[12.5px] text-muted">Their secrets are kept until the date shown; restoring a project brings its canvas back, and restoring an environment makes its secrets and references work again.</p>
      {error && <p className="mt-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12px] text-danger">{error}</p>}
      <div className="mt-3 divide-y divide-line rounded-xl border border-line-2 bg-panel">
        {deleted.map((p) => (
          <div key={deletedKey(p)} className="flex items-center gap-3 px-3 py-2 text-[12.5px]">
            <span className="text-fg">
              {p.name}
              {p.environment && <span className="text-muted"> · {p.environment}</span>}
            </span>
            <span className="font-mono text-[11px] text-subtle">{p.environment ? "environment" : p.project}</span>
            <span className="ml-auto text-[11.5px] text-muted">until {new Date(p.purge_at).toLocaleDateString()}</span>
            <button
              disabled={busy !== null}
              onClick={() => void recover(p)}
              className="h-7 rounded-lg border border-line-2 px-2.5 text-[12px] text-fg transition-colors hover:bg-fg/[0.04] disabled:opacity-40"
            >
              {busy === deletedKey(p) ? "Restoring…" : "Restore"}
            </button>
          </div>
        ))}
      </div>
    </section>
  );
}
