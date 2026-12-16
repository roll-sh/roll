import { useLocation, useNavigate } from "@tanstack/react-router";
import { useTitle } from "@/lib/use-title";
import { ArrowLeftRight, ChevronDown, ChevronRight, FileKey, HeartPulse, Keyboard, KeyRound, Lock, Plug, Radio, RefreshCw, ScrollText, Settings2, ShieldCheck, type LucideIcon } from "lucide-react";
import { createContext, Suspense, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { secretsApi, secretsWhoami, type Environment, type Link as SecretLink, type Required, type SecretsApi } from "@/lib/secrets-api";
import { stringifySearch, type Search } from "@/lib/search";
import { toFix } from "@/lib/secrets-health";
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
import { onDemand, useWarm } from "../on-demand";
import { EnvView } from "./env-view";
import { FindKey } from "./find";
import { OverviewGrid } from "./grid";
import { PeopleScope } from "./people";
import { RevealAskNote } from "./reveal-requests";
import { button, ErrorNote, useLoad } from "./ui";
import { Dialog } from "../agents/ui/dialog";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { rememberEnvs } from "@/lib/known-envs";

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
  /** Open critical and serious findings across the project (`…/health`, `toFix`): the Health tab's count. */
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
// The tabs past the overview and an environment: most of the page's code.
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
  // Its tab names the project, as a project's other tabs do ("Members · shop").
  useTitle(project ? `Secrets · ${project.name}` : null);
  if (!project) return <MissingProject crumb="Secrets" to={(p) => secretsHref(p)} />;
  return <Surface key={project.id} project={project} search={search} />;
}

/**
 * The project's secrets as every view of them reads it: the environments, what's required, what's
 * wrong, and where a view goes next (`go`). The page keeps that in the URL; the canvas's panel
 * keeps it to itself. `onWrite`: after each write, for whoever shows counts beside it.
 */
/** How long after the last write the findings' count is read again. */
const HEALTH_SETTLE_MS = 2_000;

export function useSecretsScope(project: WorkspaceProject, search: Search, go: Ctx["go"], onWrite?: () => void) {
  const ws = useWorkspace();
  const api = useMemo(() => secretsApi(project.id), [project.id]);
  const overview = useLoad(() => api.overview(), [api]);
  const required = useLoad(() => api.required(), [api]);
  const who = useLoad(() => secretsWhoami(), []);
  // Again after each write (`reloadEnvs`): findings follow writes. Not on the overview's first
  // answer, which loaded it a second time on every page.
  // Coalesced: a run of saves, tags or deletes reloads the findings once, after the last one
  // (each reload recomputes every finding of a big project).
  const [writes, setWrites] = useState(0);
  const settling = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => () => clearTimeout(settling.current), []);
  const health = useLoad(() => api.health(), [api, writes]);
  const envs = overview.data?.environments ?? [];
  const standard = envs.filter((e) => e.kind === "standard").sort((a, b) => a.position - b.position);
  const previews = envs.filter((e) => e.kind === "ephemeral");
  // ⌘K lists them by name (lib/known-envs.ts).
  useEffect(() => {
    if (overview.data) rememberEnvs(project.id, standard);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `standard` follows overview.data
  }, [overview.data, project.id]);

  const ctx: Ctx = {
    project,
    api,
    envs,
    standard,
    previews,
    reloadEnvs: () => {
      overview.reload();
      clearTimeout(settling.current);
      settling.current = setTimeout(() => setWrites((n) => n + 1), HEALTH_SETTLE_MS);
      onWrite?.();
    },
    historyDays: overview.data?.history_days ?? null,
    validityChecks: overview.data?.validity_checks ?? "off",
    leakRotate: overview.data?.leaks?.rotate ?? "off",
    search,
    go,
    resourceName: (l) => ws.inventory.get(resourceKey({ kind: l.kind as never, ref: l.ref }))?.name ?? l.ref,
    required: required.data ?? [],
    reloadRequired: required.reload,
    // Offered until the API says otherwise: it refuses the save either way.
    personal: who.data?.personal !== false,
    serious: toFix(health.data ?? []).length,
  };
  return { ctx, overview };
}

/** Everything under it reads the project's secrets through `useSecrets`. */
export function SecretsScope({ ctx, children }: { ctx: Ctx; children: ReactNode }) {
  return (
    <SecretsCtx.Provider value={ctx}>
      <PeopleScope project={ctx.project.id}>{children}</PeopleScope>
    </SecretsCtx.Provider>
  );
}

function Surface({ project, search }: { project: WorkspaceProject; search: Search }) {
  const navigate = useNavigate();
  const { ctx, overview } = useSecretsScope(project, search, (next, replace) => navigate({ href: secretsHref(project.id, next), replace }));
  useWarm(VIEWS, !!overview.data);
  const { envs } = ctx;

  const env = search.env ? envs.find((e) => e.slug === search.env) : undefined;
  const view: View = (["health", "compare", "environments", "access", "syncs", "credentials", "keys", "events", "audit"] as const).find((v) => v === search.view) ?? "overview";
  // A link to a panel that has moved tabs (`?view=syncs#transit-keys`, from before Syncs was split) goes to its tab.
  const hash = useLocation({ select: (l) => l.hash });
  // `?` opens the keyboard shortcuts (not while typing).
  const [shortcuts, setShortcuts] = useState(false);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      if (e.key !== "?" || e.metaKey || e.ctrlKey || t?.closest("input, textarea, select, [contenteditable], [role=dialog]")) return;
      e.preventDefault();
      setShortcuts(true);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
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
    <SecretsScope ctx={ctx}>
      <AppShell
        bleed
        crumb={
          <>
            <Link href={`/dashboard/projects/${project.id}`} className="min-h-6 flex min-w-0 items-center gap-2 rounded-md py-0.5 pr-1.5 pl-0.5 transition-colors hover:bg-fg/[0.05]" title="The project's canvas">
              <ProjectIcon project={project} className="size-5" />
              <span title={project.name} className="truncate">{project.name}</span>
            </Link>
            <ChevronRight className="size-3.5 shrink-0 text-faint" />
            <Link href={secretsHref(project.id)} className="min-h-6 flex items-center gap-1.5 rounded-md px-1 py-0.5 transition-colors hover:bg-fg/[0.05]">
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
          <ViewsBar env={env?.slug ?? null} view={env ? null : view} loading={!overview.data && !overview.error} onShortcuts={() => setShortcuts(true)} />
          <RevealAskNote />
          <div id="secrets-body" tabIndex={-1} className={`relative min-h-0 flex-1 overflow-y-auto outline-none ${overview.data ? "arrive" : ""}`}><Suspense fallback={<BodySkeleton />}>{body}</Suspense></div>
          <Shortcuts open={shortcuts} onClose={() => setShortcuts(false)} />
        </div>
      </AppShell>
    </SecretsScope>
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

type Tab = { view: View; label: string; Icon: LucideIcon };
type Side = Tab | { group: string; Icon: LucideIcon; items: Tab[] };

/** Overview, one tab per standard environment, then the project-wide views. */
function ViewsBar({ env, view, loading, onShortcuts }: { env: string | null; view: View | null; loading: boolean; onShortcuts: () => void }) {
  const { standard, previews, search, project, serious, go } = useSecrets();
  const path = search.path && search.path !== "/" ? search.path : undefined;
  // The project-wide views, grouped as Infisical's and Doppler's shorter navs are: what's wrong,
  // comparing, who reaches what, where values go, what happened, and the project's set-up.
  const side: Side[] = [
    { view: "health", label: "Health", Icon: HeartPulse },
    { view: "compare", label: "Compare", Icon: ArrowLeftRight },
    { view: "access", label: "Access", Icon: ShieldCheck },
    { group: "Integrations", Icon: Plug, items: [
      { view: "syncs", label: "Syncs", Icon: RefreshCw },
      { view: "credentials", label: "Credentials", Icon: Plug },
      { view: "keys", label: "Keys & certificates", Icon: FileKey },
    ] },
    { group: "Changes", Icon: ScrollText, items: [
      { view: "events", label: "Events", Icon: Radio },
      { view: "audit", label: "Audit", Icon: ScrollText },
    ] },
    { view: "environments", label: "Settings", Icon: Settings2 },
  ];
  const flat = side.flatMap((s) => ("group" in s ? s.items : [s]));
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
            {flat.map((s) => (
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
    <nav className="flex h-11 shrink-0 items-center gap-1 overflow-x-auto scroll-fade-x border-b border-line px-2 [scrollbar-width:none] max-md:hidden" aria-label="Secrets views">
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
      {side.map((s) =>
        "group" in s ? (
          <Menu key={s.group}>
            <MenuTrigger className={tab(s.items.some((i) => i.view === view))} title={s.items.map((i) => i.label).join(", ")}>
              <s.Icon className="size-3.5" />
              {s.items.find((i) => i.view === view)?.label ?? s.group}
              <ChevronDown className="size-3.5 text-muted" />
            </MenuTrigger>
            <MenuPopup align="end" className="w-52">
              {s.items.map((i) => (
                <MenuItem key={i.view} onClick={() => go({ view: i.view })}>
                  <i.Icon className="size-3.5" /> {i.label}
                </MenuItem>
              ))}
            </MenuPopup>
          </Menu>
        ) : (
          <Link key={s.view} href={secretsHref(project.id, { view: s.view })} className={tab(view === s.view)} title={s.label}>
            <s.Icon className="size-3.5" />
            {s.label}
            {s.view === "health" && serious > 0 && (
              <span className="grid h-4 min-w-4 place-items-center rounded-full bg-danger/15 px-1 font-mono text-[10px] text-danger tabular-nums" aria-label={`${serious} to fix now`}>
                {serious}
              </span>
            )}
          </Link>
        ),
      )}
      <button className={`${tab(false)} px-2`} onClick={onShortcuts} aria-label="Keyboard shortcuts" title="Keyboard shortcuts (?)">
        <Keyboard className="size-3.5" />
      </button>
    </nav>
    </>
  );
}

const SHORTCUTS: [string, string][] = [
  ["n", "Add a secret (in an environment)"],
  ["h", "History of the environment"],
  ["/", "Filter keys"],
  ["Esc", "Clear the selection, close a form"],
  ["⇧ click", "Select a range of rows"],
  ["?", "These shortcuts"],
];

/** The surface's keyboard shortcuts, which nothing else announces (`?`). */
function Shortcuts({ open, onClose }: { open: boolean; onClose: () => void }) {
  return (
    <Dialog open={open} onClose={onClose} title="Keyboard shortcuts" className="w-[min(380px,100%)]">
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-[12.5px]">
        {SHORTCUTS.map(([k, what]) => (
          <div key={k} className="contents">
            <dt>
              <kbd className="rounded border border-line-2 bg-panel-2 px-1.5 py-0.5 font-mono text-[11px]">{k}</kbd>
            </dt>
            <dd className="text-muted">{what}</dd>
          </div>
        ))}
      </dl>
    </Dialog>
  );
}
