import { useLocation, useNavigate } from "@tanstack/react-router";
import { ArrowLeftRight, ChevronDown, ChevronRight, FileKey, HeartPulse, KeyRound, Lock, Plug, Radio, RefreshCw, ScrollText, Settings2, ShieldCheck, type LucideIcon } from "lucide-react";
import { createContext, createElement, lazy, Suspense, useContext, useEffect, useMemo, type ComponentType, type ReactNode } from "react";
import { Link } from "@/components/link";
import { secretsApi, secretsWhoami, type Environment, type Link as SecretLink, type Required, type SecretsApi } from "@/lib/secrets-api";
import { stringifySearch, type Search } from "@/lib/search";
import { movedPanel } from "@/lib/secrets-tabs";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { AppShell } from "../app-shell";
import { ProjectIcon } from "../workspace/project-icon";
import { MissingProject } from "../workspace/missing-project";
import { ProjectTabs } from "../workspace/project-tabs";
import { Skeleton, SkeletonList } from "../loading";
import { useMarkBusy } from "../mark-state";
import { EnvView } from "./env-view";
import { FindKey } from "./find";
import { OverviewGrid } from "./grid";
import { button, ErrorNote, useLoad } from "./ui";

export type View = "overview" | "health" | "compare" | "environments" | "access" | "syncs" | "credentials" | "keys" | "events" | "audit";

type Ctx = {
  project: WorkspaceProject;
  api: SecretsApi;
  /** The standard environments in order, then the ephemeral ones. */
  envs: Environment[];
  standard: Environment[];
  previews: Environment[];
  reloadEnvs: () => void;
  /** How long old values are kept, in days (null: for good). */
  historyDays: number | null;
  /** Whether credentials found in code are checked with their providers. */
  validityChecks: "on" | "off";
  /** What a leaked managed key does: rotated at once, or only reported. */
  leakRotate: "managed" | "off";
  search: Search;
  /** Goes to the surface with these search params (`env`, `path`, `view`, `key`, `tab`…). */
  go: (next: Search, replace?: boolean) => void;
  /** A linked resource's name on the canvas, else its ref. */
  resourceName: (l: SecretLink) => string;
  /** The project's required keys (typed ones say what a value must be). */
  required: Required[];
  /** Expired, missing and exposed findings across the project (`…/health`): the Health tab's count. */
  serious: number;
  reloadRequired: () => void;
  /** Whether the caller can own personal values (a signed-in person, `whoami`): the operator's token and a made token can't. */
  personal: boolean;
};

const SecretsCtx = createContext<Ctx | null>(null);

export function useSecrets(): Ctx {
  const c = useContext(SecretsCtx);
  if (!c) throw new Error("useSecrets outside the Secrets surface");
  return c;
}

export const secretsHref = (project: string, search: Search = {}) => `/dashboard/projects/${project}/secrets${stringifySearch(search)}`;

/** `/dashboard/projects/$id/secrets`: the project's secrets and environment variables (docs/secrets.md). */
/**
 * A view past the overview and an environment, loaded when it opens or once the page is idle: the
 * tabs are most of the page's code, and its first load carries only what it shows. Once loaded it
 * renders at once, without passing through Suspense.
 */
function onDemand(load: () => Promise<ComponentType>) {
  let ready: ComponentType | null = null;
  const get = () => load().then((c) => (ready = c));
  const Lazy = lazy(() => get().then((c) => ({ default: c })));
  const View = () => createElement(ready ?? Lazy);
  return Object.assign(View, { warm: () => void get().catch(() => {}) });
}
const HealthView = onDemand(() => import("./health").then((m) => m.HealthView));
const CompareView = onDemand(() => import("./compare").then((m) => m.CompareView));
const EnvironmentsView = onDemand(() => import("./environments").then((m) => m.EnvironmentsView));
const AccessView = onDemand(() => import("./access").then((m) => m.AccessView));
const SyncsView = onDemand(() => import("./syncs").then((m) => m.SyncsView));
const CredentialsView = onDemand(() => import("./panels").then((m) => m.CredentialsView));
const KeysView = onDemand(() => import("./panels").then((m) => m.KeysView));
const EventsView = onDemand(() => import("./events").then((m) => m.EventsView));
const AuditView = onDemand(() => import("./audit").then((m) => m.AuditView));
const VIEWS = [HealthView, CompareView, EnvironmentsView, AccessView, SyncsView, CredentialsView, KeysView, EventsView, AuditView];

export function SecretsPage({ id, search }: { id: string; search: Search }) {
  const ws = useWorkspace();
  const project = ws.projects.find((p) => p.id === id);
  if (!project) return <MissingProject crumb="Secrets" to={(p) => secretsHref(p)} />;
  return <Surface key={project.id} project={project} search={search} />;
}

function Surface({ project, search }: { project: WorkspaceProject; search: Search }) {
  const navigate = useNavigate();
  const ws = useWorkspace();
  const api = useMemo(() => secretsApi(project.id), [project.id]);
  const overview = useLoad(() => api.overview(), [api]);
  // The other tabs' code, a few seconds after the page has its data and once the browser is idle.
  const shown = !!overview.data;
  useEffect(() => {
    if (!shown) return;
    const warm = () => VIEWS.forEach((v) => v.warm());
    let idle = 0;
    const t = setTimeout(() => {
      if ("requestIdleCallback" in window) idle = window.requestIdleCallback(warm, { timeout: 4000 });
      else warm();
    }, 3000);
    return () => {
      clearTimeout(t);
      if (idle) window.cancelIdleCallback(idle);
    };
  }, [shown]);
  const required = useLoad(() => api.required(), [api]);
  const who = useLoad(() => secretsWhoami(), []);
  // Again whenever the environments do (a write reloads them): findings follow writes.
  const health = useLoad(() => api.health(), [api, overview.data]);
  const envs = overview.data?.environments ?? [];
  const standard = envs.filter((e) => e.kind === "standard").sort((a, b) => a.position - b.position);
  const previews = envs.filter((e) => e.kind === "ephemeral");

  const ctx: Ctx = {
    project,
    api,
    envs,
    standard,
    previews,
    reloadEnvs: overview.reload,
    historyDays: overview.data?.history_days ?? null,
    validityChecks: overview.data?.validity_checks ?? "off",
    leakRotate: overview.data?.leaks?.rotate ?? "off",
    search,
    go: (next, replace) => navigate({ href: secretsHref(project.id, next), replace }),
    resourceName: (l) => ws.inventory.get(resourceKey({ kind: l.kind as never, ref: l.ref }))?.name ?? l.ref,
    required: required.data ?? [],
    reloadRequired: required.reload,
    // Offered until the API says otherwise: it refuses the save either way.
    personal: who.data?.personal !== false,
    serious: (health.data ?? []).filter((f) => f.issue === "decoy_used" || f.issue === "expired" || f.issue === "missing" || f.issue === "exposed" || f.issue === "public").length,
  };

  const env = search.env ? envs.find((e) => e.slug === search.env) : undefined;
  const view: View = (["health", "compare", "environments", "access", "syncs", "credentials", "keys", "events", "audit"] as const).find((v) => v === search.view) ?? "overview";
  // A link to a panel that has moved tabs (`?view=syncs#transit-keys`, from before Syncs was split) goes to its tab.
  const hash = useLocation({ select: (l) => l.hash });
  const moved = movedPanel(search.view, hash);
  useEffect(() => {
    if (moved) navigate({ href: `${secretsHref(project.id, { ...search, view: moved })}#${hash.replace(/^#/, "")}`, replace: true });
  }, [moved, hash, navigate, project.id, search]);

  let body: ReactNode;
  if (overview.error && !overview.data)
    body = (
      <div className="m-4 flex flex-wrap items-start gap-2">
        <ErrorNote error={`Secrets didn't load: ${overview.error}`} className="min-w-0 flex-1" />
        <button className={button} onClick={overview.reload}>
          Try again
        </button>
      </div>
    );
  else if (!overview.data) body = <BodySkeleton />;
  else if (search.env && !env) body = <ErrorNote error={`There's no environment "${search.env}" in ${project.name}.`} className="m-4" />;
  else if (env) body = <EnvView key={env.slug} env={env} />;
  else if (view === "health") body = <HealthView />;
  else if (view === "compare") body = <CompareView />;
  else if (view === "environments") body = <EnvironmentsView />;
  else if (view === "access") body = <AccessView />;
  else if (moved) body = null;
  else if (view === "syncs") body = <SyncsView />;
  else if (view === "credentials") body = <CredentialsView />;
  else if (view === "keys") body = <KeysView />;
  else if (view === "events") body = <EventsView />;
  else if (view === "audit") body = <AuditView />;
  else body = <OverviewGrid />;

  return (
    <SecretsCtx.Provider value={ctx}>
      <AppShell
        bleed
        crumb={
          <>
            <Link href={`/dashboard/projects/${project.id}`} className="flex min-w-0 items-center gap-2 rounded-md py-0.5 pr-1.5 pl-0.5 transition-colors hover:bg-fg/[0.05]" title="The project's canvas">
              <ProjectIcon project={project} className="size-5" />
              <span title={project.name} className="truncate">{project.name}</span>
            </Link>
            <ChevronRight className="size-3.5 shrink-0 text-faint" />
            <Link href={secretsHref(project.id)} className="flex items-center gap-1.5 rounded-md px-1 py-0.5 transition-colors hover:bg-fg/[0.05]">
              <KeyRound className="size-3.5 text-muted" />
              Secrets
            </Link>
          </>
        }
        actions={
          <>
            <FindKey />
            <ProjectTabs project={project.id} current="secrets" />
          </>
        }
      >
        <div className="absolute inset-0 flex flex-col">
          <ViewsBar env={env?.slug ?? null} view={env ? null : view} loading={!overview.data && !overview.error} />
          <div className={`relative min-h-0 flex-1 overflow-y-auto ${overview.data ? "arrive" : ""}`}><Suspense fallback={<BodySkeleton />}>{body}</Suspense></div>
        </div>
      </AppShell>
    </SecretsCtx.Provider>
  );
}

/** The body's place while the environments load: rows like the overview's. */
function BodySkeleton() {
  useMarkBusy(true);
  return (
    <div aria-busy="true" className="skeleton-in mx-auto max-w-5xl p-4">
      <span className="sr-only" role="status">
        Loading
      </span>
      <SkeletonList rows={5} tile={false} />
    </div>
  );
}

const tab = (on: boolean) =>
  `flex h-7 shrink-0 items-center gap-1.5 rounded-md border px-2.5 text-[12.5px] font-[510] tracking-[-0.01em] transition-colors duration-150 ${
    on ? "border-line-2 bg-panel-2 text-fg shadow-card inset-shadow-highlight" : "border-transparent text-muted hover:bg-fg/[0.04] hover:text-fg"
  }`;

/** Overview, one tab per standard environment, then the project-wide views. */
function ViewsBar({ env, view, loading }: { env: string | null; view: View | null; loading: boolean }) {
  const { standard, previews, search, project, serious, go } = useSecrets();
  const path = search.path && search.path !== "/" ? search.path : undefined;
  const side: { view: View; label: string; Icon: LucideIcon }[] = [
    { view: "health", label: "Health", Icon: HeartPulse },
    { view: "compare", label: "Compare", Icon: ArrowLeftRight },
    { view: "environments", label: "Environments", Icon: Settings2 },
    { view: "access", label: "Access", Icon: ShieldCheck },
    { view: "syncs", label: "Syncs", Icon: RefreshCw },
    { view: "credentials", label: "Credentials", Icon: Plug },
    { view: "keys", label: "Keys & certificates", Icon: FileKey },
    { view: "events", label: "Events", Icon: Radio },
    { view: "audit", label: "Audit", Icon: ScrollText },
  ];
  return (
    <>
    {/* A phone: one select (Overview, each environment, then the views), as the project's views
        are; the bar ran off the edge with no sign of the rest. */}
    <div className="flex h-11 shrink-0 items-center border-b border-line px-2 md:hidden">
      <label className="relative flex h-8 w-full items-center">
        <span className="sr-only">Secrets view</span>
        <select
          value={env ? `env:${env}` : `view:${view ?? "overview"}`}
          onChange={(e) => {
            const [kind, value] = e.target.value.split(/:(.*)/s);
            go(kind === "env" ? { env: value, path } : value === "overview" ? { path } : { view: value });
          }}
          className="h-full w-full appearance-none rounded-md border border-line-2 bg-canvas pr-7 pl-2.5 text-[12.5px] font-medium text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
        >
          <option value="view:overview">Overview</option>
          {standard.length > 0 && (
            <optgroup label="Environments">
              {standard.map((e) => (
                <option key={e.slug} value={`env:${e.slug}`}>
                  {e.name} ({e.secrets})
                </option>
              ))}
            </optgroup>
          )}
          <optgroup label="Project">
            {side.map((s) => (
              <option key={s.view} value={`view:${s.view}`}>
                {s.label}
                {s.view === "health" && serious > 0 ? ` (${serious} to fix)` : ""}
              </option>
            ))}
          </optgroup>
        </select>
        <ChevronDown aria-hidden className="pointer-events-none absolute right-2 size-3.5 text-muted" />
      </label>
    </div>
    <nav className="flex h-11 shrink-0 items-center gap-1 overflow-x-auto border-b border-line px-2 [scrollbar-width:none] max-md:hidden" aria-label="Secrets views">
      <Link href={secretsHref(project.id, { path })} className={tab(view === "overview")}>
        Overview
      </Link>
      <span className="mx-1 h-4 w-px shrink-0 bg-line-2" />
      {loading && (
        <span aria-hidden className="skeleton-in flex gap-1">
          {[88, 72, 96].map((w) => (
            <Skeleton key={w} className="h-7 rounded-md" style={{ width: w }} />
          ))}
        </span>
      )}
      {standard.map((e) => (
        <Link key={e.slug} href={secretsHref(project.id, { env: e.slug, path })} className={tab(env === e.slug)} title={`${e.name} (${e.slug})`}>
          {e.protected && <Lock className="size-3.5 text-muted" aria-label="protected" />}
          {e.name}
          <span className="grid h-4 min-w-4 place-items-center rounded-full bg-fg/[0.06] px-1 font-mono text-[10px] text-muted tabular-nums">{e.secrets}</span>
        </Link>
      ))}
      {previews.length > 0 && (
        <Link href={secretsHref(project.id, { view: "environments" })} className={`${tab(false)} text-subtle`} title="Preview environments (ephemeral)">
          +{previews.length} {previews.length === 1 ? "preview" : "previews"}
        </Link>
      )}
      <span className="ml-auto" />
      {side.map((s) => (
        <Link key={s.view} href={secretsHref(project.id, { view: s.view })} className={tab(view === s.view)} title={s.label}>
          {/* Icons alone up to 1400px, labels alone up to 2xl, both above: the bar fits without scrolling from 1280px. */}
          <s.Icon className="size-3.5 min-[1400px]:max-2xl:hidden" />
          <span className="max-[1400px]:hidden">{s.label}</span>
          {s.view === "health" && serious > 0 && (
            <span className="grid h-4 min-w-4 place-items-center rounded-full bg-danger/15 px-1 font-mono text-[10px] text-danger tabular-nums" aria-label={`${serious} to fix now`}>
              {serious}
            </span>
          )}
        </Link>
      ))}
    </nav>
    </>
  );
}
