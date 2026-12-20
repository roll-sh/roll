import { HorizonMark } from "@roll/brand";
import { useTitle } from "@/lib/use-title";
import { useNavigate } from "@tanstack/react-router";
import { ArrowLeft, ChevronDown, ExternalLink, Moon, Pause, Play, Rocket, RotateCw, Sun } from "lucide-react";
import { Suspense, useCallback, useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import {
  appsApi,
  followChanges,
  hostOf,
  isOperatorOnly,
  isPending,
  mainEnvironment,
  PRODUCTION,
  SERVICE_NAME,
  sourceLabel,
  type Deployment,
  type Environment,
  type NewDeploy,
  type OpenAlert,
  type Overview,
  type Service,
  type Silence,
} from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { confirmAction } from "../confirm-dialog";
import { workspace, useWorkspace } from "@/lib/workspace-store";
import { refreshNeedsYou } from "@/lib/home-waiting";
import { AppShell } from "../app-shell";
import { btn, Connecting, EmptyPanel, input, LoadError, Offline, primary } from "../ui";
import { Deployments } from "./deployments";
import { DomainsTab } from "./domains";
import { anyPending, POLL_BUSY_MS, POLL_IDLE_MS, POLL_STREAMED_MS, useDeployMark, usePageVisible } from "./live";
import { MetricsTab } from "./metrics";
import { PreviewSeedCard } from "./preview-seed";
import { SkeletonPanel } from "../loading";
import { onDemand, useWarm } from "../on-demand";
import { type TableView, viewToSearch } from "@/lib/apps-browse";
import { absent, clock, DeployBadge, deployLabel, message, regionLine, RunnerError, since, StateBadge, SureButton, until, useRunner, type Runner } from "./shared";
import { RedeployBanner, VariablesTab } from "./variables";

/** The roll Postgres databases `service` links, each with `env`'s own branch of it when it has data of its own (the Data tab's pointer). */
export function linkedPostgres(service: Pick<Service, "links">, env: Pick<Environment, "data"> | null): { ref: string; branch?: string }[] {
  return (service.links ?? [])
    .filter((l) => l.kind === "postgres")
    .map((l) => ({ ref: l.ref, branch: env?.data?.branches.find((b) => b.kind === "postgres" && b.ref === l.ref)?.branch }));
}

export const SERVICE_TABS = ["code", "deployments", "data", "logs", "metrics", "events", "variables", "jobs", "shell", "domains", "usage", "settings"] as const;
export type ServiceTab = (typeof SERVICE_TABS)[number];

const TAB_LABEL: Record<ServiceTab, string> = {
  code: "Code",
  deployments: "Deployments",
  data: "Data",
  logs: "Logs",
  metrics: "Metrics",
  variables: "Variables",
  jobs: "Jobs",
  shell: "Shell",
  domains: "Domains",
  usage: "Usage",
  events: "Events",
  settings: "Settings",
};

interface Loaded {
  service: Service;
  env: Environment | null;
  deploys: Deployment[] | null;
  /** Why the environment or its deployments couldn't be read (shown with a Retry, never as
   *  "nothing deployed" or "no deployments"). */
  envError: string | null;
  deploysError: string | null;
}

type Read<T> = { value: T; error: null } | { value: null; error: string };
const read = <T,>(p: Promise<T>): Promise<Read<T>> =>
  p.then(
    (value) => ({ value, error: null }),
    (e: unknown) => ({ value: null, error: message(e) }),
  );

/**
 * The service, the environment shown, and its deployments: read again on each of the service's
 * changes (`…/changes`), and polled only as a safety net while that stream is up; without it,
 * polled quickly while a deploy is on its way.
 */
function useService(id: string, envName: string | undefined) {
  const [data, setData] = useState<Loaded | null>(null);
  const [state, setState] = useState<"loading" | "ready" | "missing" | "admins" | "offline">("loading");
  const [poke, setPoke] = useState(0);
  const [streamed, setStreamed] = useState(false);
  const visible = usePageVisible();

  const load = useCallback(async (): Promise<Loaded | null> => {
    try {
      const service = await appsApi.service(id);
      const name = envName ?? mainEnvironment(service)?.name;
      // An environment that isn't there (a typed `?env=`) is "nothing deployed"; any other
      // failure says so.
      const [env, deploys] = name
        ? await Promise.all([read(appsApi.environment(id, name).catch(absent)), read(appsApi.deploys(id, name))])
        : [{ value: null, error: null }, { value: [], error: null }];
      const next = { service, env: env.value, deploys: deploys.value, envError: env.error, deploysError: deploys.error };
      setData(next);
      setState("ready");
      return next;
    } catch (e) {
      // rolld answers a missing service with a 404, a person who isn't roll's admin with a 403
      // (operator_only); fetch failing means rolld isn't there at all.
      setState(e instanceof ApiError && e.status === 404 ? "missing" : isOperatorOnly(e) ? "admins" : "offline");
      return null;
    }
  }, [id, envName]);

  useEffect(() => {
    if (!visible) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      const got = await load();
      if (!alive) return;
      const busy = got && (anyPending([got.service]) || got.deploys?.some((d) => ["queued", "building", "deploying"].includes(d.status)));
      timer = setTimeout(loop, streamed ? POLL_STREAMED_MS : busy ? POLL_BUSY_MS : POLL_IDLE_MS);
    };
    void loop();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [load, poke, visible, streamed]);

  // A burst of ticks (a deploy's steps) is one read.
  useEffect(() => {
    if (!visible) return;
    let t: ReturnType<typeof setTimeout> | undefined;
    const stop = followChanges(id, {
      onOpen: setStreamed,
      onChange: () => {
        clearTimeout(t);
        t = setTimeout(() => void load(), 250);
      },
    });
    return () => {
      clearTimeout(t);
      stop();
      setStreamed(false);
    };
  }, [id, load, visible]);

  return { data, state, refresh: () => setPoke((n) => n + 1) };
}

const NEW_ENV = "\u0000new";

/** A new environment: its name, for a repo the branch that deploys to it on every push, and
 *  the environment whose variables it starts with. Its data is its own by default, said once. */
function NewEnvironment({
  repo,
  envs,
  busy,
  onCancel,
  onCreate,
}: {
  repo: boolean;
  envs: string[];
  busy: boolean;
  onCancel: () => void;
  onCreate: (name: string, branch: string | null, variablesFrom: string | null, everyService: boolean) => void;
}) {
  const [name, setName] = useState("");
  const [branch, setBranch] = useState("");
  const [every, setEvery] = useState(false);
  const [from, setFrom] = useState(envs.includes(PRODUCTION) ? PRODUCTION : "");
  const ok = SERVICE_NAME.test(name);
  return (
    <form
      className="rise mt-3 flex flex-wrap items-end gap-2 rounded-xl border border-line bg-panel px-4 py-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok) onCreate(name, branch.trim() || null, from || null, every);
      }}
    >
      <label className="flex flex-col gap-1 text-[12px] text-muted">
        Name
        <input autoFocus value={name} onChange={(e) => setName(e.target.value.toLowerCase())} placeholder="staging" spellCheck={false} className={`${input} w-40 font-mono text-[12px]`} />
      </label>
      {repo && (
        <label className="flex flex-col gap-1 text-[12px] text-muted">
          Deploys on pushes to
          <input value={branch} onChange={(e) => setBranch(e.target.value)} placeholder="a branch (optional)" spellCheck={false} className={`${input} w-48 font-mono text-[12px]`} />
        </label>
      )}
      {envs.length > 0 && (
        <label className="flex flex-col gap-1 text-[12px] text-muted">
          Variables from
          <select value={from} onChange={(e) => setFrom(e.target.value)} className={`${input} w-40 font-mono text-[12px]`}>
            <option value="">none</option>
            {envs.map((e) => (
              <option key={e} value={e}>
                {e}
              </option>
            ))}
          </select>
        </label>
      )}
      <label className="inline-flex items-center gap-1.5 pb-2 text-[12px] text-muted" title="One environment for the whole project: each of its services gets it">
        <input type="checkbox" checked={every} onChange={(e) => setEvery(e.target.checked)} />
        Every service in the project
      </label>
      <button type="submit" className={primary} disabled={!ok || busy}>
        Create
      </button>
      <button type="button" className={btn} onClick={onCancel}>
        Cancel
      </button>
      <p className="basis-full text-[12px] text-muted">Each database it links is its own: a copy of production's, masked and subset as the project's previews are.</p>
    </form>
  );
}

/**
 * Why the environment isn't serving as usual, one line each with its fix: paused by the
 * project's spending limit, in maintenance, private, waiting for a commit's checks, a domain or
 * its certificate failing (Render's and Railway's banners on the service itself).
 */
/**
 * The newest deployment, from any tab (Vercel's and Railway's deploy toast): on its way, its step
 * and since when; failed while another stays live, why. Its build log is a click away. The
 * Deployments tab lists it itself.
 */
function DeployStrip({ latest: d, live, onOpen }: { latest: Deployment | null; live: string | null; onOpen: () => void }) {
  if (!d) return null;
  const going = isPending(d.status);
  const failed = d.status === "failed" && d.id !== live;
  if (!going && !failed) return null;
  const what = d.revision ? d.revision.slice(0, 7) : d.message || d.id;
  return (
    <div role="status" className={`rise mt-4 flex flex-wrap items-center gap-x-3 gap-y-1.5 rounded-xl border px-4 py-2.5 text-[13px] ${failed ? "border-danger/40 bg-danger/[0.06]" : "border-line bg-panel"}`}>
      <DeployBadge status={d.status} />
      <span className="min-w-0 flex-1 truncate">
        <span className="font-mono text-[12px] text-muted">{what}</span>
        <span className="text-subtle">
          {failed ? ` · ${d.error ?? "failed"}${live ? ": the live deployment keeps serving" : ""}` : ` · started ${since(d.started_at ?? d.created_at)}`}
        </span>
      </span>
      <button type="button" onClick={onOpen} className="shrink-0 text-[12.5px] text-accent hover:underline">
        {failed ? "See why" : "View the build log"}
      </button>
    </div>
  );
}

function Conditions({ service, env, runner, go }: { service: Service; env: Environment; runner: Runner; go: (next: { env?: string; tab?: ServiceTab }) => void }) {
  const [capped, setCapped] = useState(false);
  useEffect(() => {
    let live = true;
    appsApi.limits(service.project).then((l) => live && setCapped(l.capped), () => {});
    return () => {
      live = false;
    };
  }, [service.project, env.state]);
  // Its open alerts and silences here, read again with each read of the environment (a minute's
  // judgment opens or clears an alert). Quiet when they can't be read: Notifications and
  // Settings say why.
  const [alerts, setAlerts] = useState<OpenAlert[]>([]);
  const [silences, setSilences] = useState<Silence[]>([]);
  const [acked, setAcked] = useState(0);
  useEffect(() => {
    let live = true;
    appsApi.alerts(service.project).then((a) => live && setAlerts(a.filter((x) => x.service === service.id && x.environment === env.name)), () => {});
    appsApi.silences(service.id, env.name).then((s) => live && setSilences(s), () => {});
    return () => {
      live = false;
    };
  }, [service.project, service.id, env, acked]);
  const lines: { key: string; danger?: boolean; text: ReactNode; action?: ReactNode }[] = [];
  // A repeating silence is quiet only inside its windows: Settings lists those.
  for (const q of silences.filter((q) => !q.every))
    lines.push({
      key: `silence:${q.id}`,
      text: `${q.alerts.length ? `Some alerts (${q.alerts.join(", ")}) are` : "Alerts are"} silenced, ending ${until(q.until)}: ${q.reason}`,
      action: (
        <button type="button" className={btn} onClick={() => go({ tab: "settings" })}>
          Settings
        </button>
      ),
    });
  for (const a of alerts) {
    const tab = alertTab(a.kind);
    lines.push({
      key: `alert:${a.id}`,
      danger: !a.acked,
      text: (
        <>
          {alertAbout(a, service.name, env.name)} <span className="text-subtle">· {since(a.opened_at)}</span>
          {a.acked && <span className="text-subtle"> · acknowledged by {a.acked.by}</span>}
        </>
      ),
      action: (
        <>
          <button type="button" className={btn} onClick={() => go({ tab })}>
            {tab === "logs" ? "See the logs" : tab === "metrics" ? "See the metrics" : tab === "deployments" ? "See its build log" : "See its events"}
          </button>
          {!a.acked && (
            <button type="button" className={btn} disabled={runner.busy !== null} title="Stops its escalation; it stays open until it clears" onClick={() => void runner.run("ack", () => appsApi.ackAlert(service.project, a.id)).then((r) => r && (setAcked((n) => n + 1), void refreshNeedsYou()))}>
              Acknowledge
            </button>
          )}
        </>
      ),
    });
  }
  if (capped)
    lines.push({
      key: "capped",
      danger: true,
      text: "Paused: the project reached its spending limit for the month, so its services are stopped and nothing deploys.",
      action: (
        <button type="button" className={btn} onClick={() => go({ tab: "settings" })}>
          Raise the limit
        </button>
      ),
    });
  if (env.held_why)
    lines.push({ key: "held-why", danger: true, text: `Deploys are held: this environment ${env.held_why}.` });
  if (env.held_after)
    lines.push({
      key: "held",
      text: (
        <>
          Deploys are held after the rollback <span className="font-mono">{env.held_after}</span>: pushes, deploy hooks and tag moves aren't put live until you deploy or resume them.
        </>
      ),
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("resume-deploys", () => appsApi.putEnvironment(service.id, env.name, { held: false }))}>
          Resume deploys
        </button>
      ),
    });
  for (const c of env.credentials_ending ?? [])
    lines.push({
      key: `credential-${c.kind}-${c.ref}-${c.deployment ?? ""}`,
      danger: true,
      text: (
        <>
          {c.deployment ? (
            <>
              Deployment <span className="font-mono">{c.deployment}</span>
            </>
          ) : (
            "An instance here"
          )}{" "}
          will lose its credential {until(c.at)}: it still runs with the {c.kind} link <span className="font-mono">{c.ref}</span>'s old one. A redeploy picks up the new one.
        </>
      ),
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null || !env.active} onClick={() => runner.run("redeploy", () => appsApi.redeploy(service.id, env.name))}>
          Redeploy
        </button>
      ),
    });
  if (env.frozen)
    lines.push({
      key: "frozen",
      text: `Deploys are frozen${env.freeze?.reason ? `: ${env.freeze.reason}` : ""}. Pushes and hooks build without going live; deploying by hand needs an override; a rollback always works.`,
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("unfreeze", () => appsApi.putEnvironment(service.id, env.name, { freeze: null }))}>
          Lift the freeze
        </button>
      ),
    });
  if (env.held)
    lines.push({
      key: "held-by-you",
      text: "Deploys are held: pushes, deploy hooks and tag moves build without going live. Put one live from Deployments when you're ready.",
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("resume-deploys", () => appsApi.putEnvironment(service.id, env.name, { held: false }))}>
          Resume deploys
        </button>
      ),
    });
  if (env.shares_production_data)
    lines.push({
      key: "shares-data",
      text: env.cannot_branch?.length ? `Shares production's data: ${env.cannot_branch.join(", ")} can't have its own yet.` : "Shares production's database: what it runs, a migration too, writes production's data.",
      action: env.cannot_branch?.length ? undefined : (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("own-data", () => appsApi.putEnvironment(service.id, env.name, { data: "branch" }))}>
          Give it its own data
        </button>
      ),
    });
  const unmasked = env.data?.branches.filter((b) => !b.masked) ?? [];
  if (unmasked.length)
    lines.push({
      key: "unmasked-data",
      text: `A copy of production's data, not masked (${unmasked.map((b) => `${b.kind} ${b.ref}`).join(", ")}): only admins reach it.`,
    });
  for (const f of env.data?.failed ?? [])
    lines.push({ key: `no-copy-${f.kind}-${f.ref}`, text: `No copy of ${f.kind} ${f.ref}: ${f.error}` });
  for (const l of env.data?.left_out ?? [])
    lines.push({ key: `left-out-${l.kind}-${l.ref}`, text: `No copy of ${l.kind} ${l.ref}: ${l.why}` });
  if (env.paused)
    lines.push({
      key: "paused",
      text: "Paused: nothing runs, wakes, deploys or is scheduled here until it's resumed.",
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("resume", () => appsApi.putEnvironment(service.id, env.name, { paused: false }))}>
          Resume
        </button>
      ),
    });
  if (env.maintenance)
    lines.push({
      key: "maintenance",
      text: "In maintenance: visitors get the maintenance page (its own URLs still answer).",
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("maintenance", () => appsApi.putEnvironment(service.id, env.name, { maintenance: false }))}>
          End maintenance
        </button>
      ),
    });
  if (env.private)
    lines.push({
      key: "private",
      text: "Private: only visitors who bring its link get in.",
      action: (
        <button type="button" className={btn} onClick={() => go({ tab: "settings" })}>
          Access settings
        </button>
      ),
    });
  if (env.base_updated?.length)
    lines.push({
      key: "base",
      text: (
        <>
          Its base image {env.base_updated.map((b) => <span key={b} className="font-mono">{b} </span>)}was updated since this deployment was built: a deploy without the cache gets its fixes.
        </>
      ),
      action: (
        <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => runner.run("rebuild", () => appsApi.deploy(service.id, env.name, { no_cache: true }))}>
          Deploy without the cache
        </button>
      ),
    });
  if (env.waiting_for_ci)
    lines.push({ key: "ci", text: <>Waiting for the checks on <span className="font-mono">{env.waiting_for_ci.slice(0, 8)}</span> before it deploys.</> });
  for (const d of env.domains.filter((d) => d.kind === "custom" && (d.status === "failed" || d.tls === "failed")))
    lines.push({
      key: `domain:${d.hostname}`,
      danger: true,
      text: (
        <>
          <span className="font-mono">{d.hostname}</span>: {d.tls === "failed" ? `its certificate failed${d.tls_error ? `: ${d.tls_error}` : ""}` : (d.error ?? "it doesn't verify")}
        </>
      ),
      action: (
        <button type="button" className={btn} onClick={() => go({ tab: "domains" })}>
          Open Domains
        </button>
      ),
    });
  if (lines.length === 0) return null;
  return (
    <ul className="rise mt-4 divide-y divide-line overflow-hidden rounded-xl border border-line bg-panel" aria-label="Why it isn't serving as usual">
      {lines.map((l) => (
        <li key={l.key} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-2.5 text-[13px]">
          <i className={`size-1.5 shrink-0 rounded-full ${l.danger ? "bg-danger" : "bg-accent"}`} />
          <span className={`min-w-0 flex-1 ${l.danger ? "text-fg" : "text-muted"}`}>{l.text}</span>
          {/* On a phone, under the text (beside it, the text was three words a line). */}
          {l.action && <span className="flex flex-wrap gap-2 max-sm:w-full max-sm:pl-4.5">{l.action}</span>}
        </li>
      ))}
    </ul>
  );
}

/** An alert's message on its own service's page: without the "site in production: " its
 *  message starts with, capitalised. */
function alertAbout(a: OpenAlert, service: string, env: string) {
  const prefix = `${service} in ${env}: `;
  const about = a.about.startsWith(prefix) ? a.about.slice(prefix.length) : a.about;
  return `Alert: ${about}`;
}

/** The tab that shows why an alert fired. */
function alertTab(kind: string): ServiceTab {
  if (kind === "alert.log") return "logs";
  // A failed deploy's why is its build log, on Deployments.
  if (kind === "deploy.failed") return "deployments";
  if (["alert.errors", "alert.latency", "alert.memory", "alert.cpu", "alert.capacity", "alert.metric", "alert.route", "alert.anomaly", "alert.slo"].includes(kind)) return "metrics";
  return "events";
}

/** `/dashboard/apps/$id`: a service, one environment at a time. */
// The tabs past Deployments, Metrics, Variables and Domains: most of the page's code.
const JobsTab = onDemand(() => import("./jobs").then((m) => m.JobsTab));
const ShellTab = onDemand(() => import("./shell").then((m) => m.ShellTab));
const FormsPanel = onDemand(() => import("./forms").then((m) => m.FormsPanel));
const RuntimeLogs = onDemand(() => import("./logs").then((m) => m.RuntimeLogs));
const SettingsTab = onDemand(() => import("./settings").then((m) => m.SettingsTab));
const UsageTab = onDemand(() => import("./usage").then((m) => m.UsageTab));
const EventsTab = onDemand(() => import("./activity").then((m) => m.EventsTab));
const FunctionCode = onDemand(() => import("./function-code").then((m) => m.FunctionCode));
const DataTab = onDemand(() => import("./data").then((m) => m.DataTab));
const TAB_CODE = [FunctionCode, JobsTab, ShellTab, FormsPanel, RuntimeLogs, SettingsTab, UsageTab, EventsTab, DataTab];

export function ServicePage({ id, env: envParam, tab: tabParam, logQuery, logBack, dataView = null }: { id: string; env?: string; tab?: string; logQuery?: string; logBack?: string; dataView?: TableView | null }) {
  const navigate = useNavigate();
  const ws = useWorkspace();
  const tab: ServiceTab = SERVICE_TABS.includes(tabParam as ServiceTab) ? (tabParam as ServiceTab) : "deployments";
  const { data, state, refresh } = useService(id, envParam);
  const runner = useRunner(refresh);
  useWarm(TAB_CODE, !!data);
  const [overview, setOverview] = useState<Overview | null>(null);
  const [adding, setAdding] = useState(false);
  // Deploy's options: a revision (Render's deploy a specific commit), no traffic (Vercel's
  // preview, then promote), without the cache.
  const [opts, setOpts] = useState(false);
  const [rev, setRev] = useState("");
  const [noTraffic, setNoTraffic] = useState(false);
  const [noCache, setNoCache] = useState(false);
  const [image, setImage] = useState("");
  const [note, setNote] = useState("");
  useEffect(() => {
    appsApi.overview().then(setOverview, () => {});
  }, []);
  useDeployMark(data ? [data.service] : null);
  // Its name in the tab when the route's loader couldn't give it (a first load the server
  // rendered, or rolld slower than the navigation waits).
  useTitle(data?.service.name);

  const go = (next: { env?: string; tab?: ServiceTab }) => {
    const e = next.env ?? envParam;
    const t = next.tab ?? tab;
    const q = new URLSearchParams();
    if (e && e !== PRODUCTION) q.set("env", e);
    if (t !== "deployments") q.set("tab", t);
    const s = q.toString();
    runner.setError(null);
    void navigate({ href: `/dashboard/apps/${encodeURIComponent(id)}${s ? `?${s}` : ""}`, replace: true });
  };
  // The Data tab's open table in the URL (`?tab=data&table=…&sort=…&where=…&page=…`), so a view can be sent.
  const dataUrl = (v: TableView | null) => {
    const p = new URLSearchParams();
    if (envParam && envParam !== PRODUCTION) p.set("env", envParam);
    p.set("tab", "data");
    for (const [k, x] of Object.entries(v ? viewToSearch(v) : {})) p.set(k, x);
    void navigate({ href: `/dashboard/apps/${encodeURIComponent(id)}?${p.toString()}`, replace: true });
  };
  // A Logs search in the URL (`?tab=logs&q=…&back=30`), so a teammate opens the same one.
  const logUrl = (q: string, days: number) => {
    const p = new URLSearchParams();
    if (envParam && envParam !== PRODUCTION) p.set("env", envParam);
    p.set("tab", "logs");
    if (q.trim()) p.set("q", q.trim());
    if (days !== 7) p.set("back", String(days));
    void navigate({ href: `/dashboard/apps/${encodeURIComponent(id)}?${p.toString()}`, replace: true });
  };

  const service = data?.service;
  const project = service ? ws.projects.find((p) => p.id === service.project) : undefined;
  const crumb = (
    <>
      {project ? (
        <Link href={`/dashboard/projects/${encodeURIComponent(project.id)}`} className="text-muted hover:text-fg">
          {project.name}
        </Link>
      ) : (
        <span className="text-muted">Apps</span>
      )}{" "}
      <span className="text-subtle">/</span> {service?.name ?? id}
    </>
  );

  if (state === "admins" && !data)
    return (
      <AppShell crumb={crumb}>
        <EmptyPanel>
          <HorizonMark state="sleep" size={40} />
          <h2 className="text-[15px] font-medium">Only roll's admins manage services for now</h2>
          <p className="max-w-md text-[13px] text-muted">Its deploys, settings and logs open for them: ask one for what needs changing here.</p>
          <Link href="/dashboard" className={btn}>
            <ArrowLeft className="size-3.5" /> Projects
          </Link>
        </EmptyPanel>
      </AppShell>
    );
  if (state === "offline" && !data)
    return (
      <AppShell crumb={crumb}>
        <Offline />
      </AppShell>
    );
  if (state === "missing" || (state !== "loading" && !service))
    return (
      <AppShell crumb={crumb}>
        <EmptyPanel>
          <HorizonMark state="sleep" size={40} />
          <h2 className="text-[15px] font-medium">No service {id}</h2>
          <p className="max-w-md text-[13px] text-muted">It may have been deleted, or the link is wrong.</p>
          <Link href="/dashboard" className={btn}>
            <ArrowLeft className="size-3.5" /> Projects
          </Link>
        </EmptyPanel>
      </AppShell>
    );
  if (!data || !service)
    return (
      <AppShell crumb={crumb}>
        <Connecting />
      </AppShell>
    );

  const env = data.env;
  const envName = env?.name ?? envParam ?? mainEnvironment(service)?.name ?? PRODUCTION;
  const st = env?.state ?? "none";
  const asleep = st === "stopped" || st === "suspended";
  const awake = env?.instances.filter((i) => i.state === "running" || i.state === "waking" || i.state === "deploying").length ?? 0;
  const localUrl = env?.port && typeof window !== "undefined" ? `http://${window.location.hostname}:${env.port}` : null;
  const deploy = (body: NewDeploy = {}) => runner.run("deploy", () => appsApi.deploy(service.id, envName, body));

  const redeploy = () => runner.run("redeploy", () => appsApi.redeploy(service.id, envName));
  const upload = service.source.kind === "upload";
  // A function from the dashboard: its files on the Code tab, each save a deploy.
  const isFunction = service.source.kind === "upload" && !!service.source.function;
  // A template's rows, or a linked roll Postgres' way in (its console, a read-only query).
  const hasData = !!service.template || !!service.links?.some((l) => l.kind === "postgres");
  // What a crash's "Roll back" goes to: the newest deployment that was live before this one.
  const previous = data.deploys?.find((d) => d.status === "inactive" && d.id !== env?.active?.id && d.image && !d.pruned_at) ?? null;
  const busy = runner.busy !== null;

  return (
    <AppShell
      crumb={crumb}
      // On a phone the actions besides the deploy are their icons (each has its title).
      actions={
        <>
          {service.run.type === "cron" && (
            <button className={`${btn} shrink-0`} disabled={busy || !env?.active} onClick={() => runner.run("run", () => appsApi.runNow(service.id, envName))} title="Start a run of the live deployment now">
              <Play className="size-3.5" /> <span className="max-sm:sr-only">Run now</span>
            </button>
          )}
          {env?.paused ? (
            <button className={`${btn} shrink-0`} disabled={busy} onClick={() => runner.run("resume", () => appsApi.putEnvironment(service.id, envName, { paused: false }))} title="Run, wake, deploy and schedule again">
              <Play className="size-3.5" /> <span className="max-sm:sr-only">Resume</span>
            </button>
          ) : service.run.type !== "web" ? (
            // A worker's floor (and a schedule) would start it again: sleeping isn't stopping.
            <SureButton className={`${btn} shrink-0`} disabled={busy || !env} sure="Sure? Pause it" onSure={() => runner.run("pause", () => appsApi.putEnvironment(service.id, envName, { paused: true }))} title="Stop its instances; nothing runs, deploys or is scheduled until it's resumed">
              <Pause className="size-3.5" /> <span className="max-sm:sr-only">Pause</span>
            </SureButton>
          ) : asleep ? (
            <button className={`${btn} shrink-0`} disabled={busy || !env?.active} onClick={() => runner.run("wake", () => appsApi.wake(service.id, envName))} title="Start an instance now">
              <Sun className="size-3.5" /> <span className="max-sm:sr-only">Wake</span>
            </button>
          ) : (
            <SureButton className={`${btn} shrink-0`} disabled={busy || st !== "running"} sure="Sure? Stop it now" onSure={() => runner.run("sleep", () => appsApi.sleep(service.id, envName))} title="Scale to zero now (the next request wakes it)">
              <Moon className="size-3.5" /> <span className="max-sm:sr-only">Sleep</span>
            </SureButton>
          )}
          <SureButton className={`${btn} shrink-0`} disabled={busy || !env?.active} sure="Sure? Restart" onSure={() => runner.run("restart", () => appsApi.restart(service.id, envName))} title="Replace the instances with fresh ones">
            <RotateCw className="size-3.5" /> <span className="max-sm:sr-only">Restart</span>
          </SureButton>
          {isFunction && !env?.active ? (
            <button className={`${primary} !py-1 !text-[12px]`} disabled={busy} onClick={() => go({ tab: "code" })} title="Edit its files and save: each save deploys">
              <Rocket className="size-3.5" /> Edit the code
            </button>
          ) : upload && !env?.active ? (
            // Nothing to redeploy yet: its first deploy is a folder (or `roll up`).
            <button className={`${primary} !py-1 !text-[12px]`} disabled={busy} onClick={() => go({ tab: "deployments" })} title="Drop a folder on Deployments, or run roll up in its directory">
              <Rocket className="size-3.5" /> Deploy a folder
            </button>
          ) : upload ? (
            <button className={`${primary} !py-1 !text-[12px]`} disabled={busy || !env?.active} onClick={redeploy} title="Run the live image again with the current variables and settings (new code: roll up)">
              <Rocket className="size-3.5" /> Redeploy
            </button>
          ) : (
            <span className="inline-flex">
              <button className={`${primary} !rounded-r-none !py-1 !text-[12px]`} disabled={busy} onClick={() => deploy()} title="Build the source and roll it out">
                <Rocket className="size-3.5" /> Deploy
              </button>
              <button className={`${primary} !rounded-l-none border-l border-bg/20 !px-1.5 !py-1 !text-[12px]`} disabled={busy} aria-expanded={opts} aria-label="Deploy options" title={service.source.kind === "image" ? "Another tag, a message, no traffic" : "A revision, a message, no traffic, without the cache"} onClick={() => setOpts((o) => !o)}>
                <ChevronDown className="size-3.5" />
              </button>
            </span>
          )}
        </>
      }
    >
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div className="min-w-0">
          <h1 title={service.name} className="truncate text-2xl font-semibold tracking-[-0.04em]">{service.name}</h1>
          <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[13px] text-muted">
            <StateBadge state={st} />
            {/* What's up now: a sleeping or frozen instance isn't one serving. */}
            {awake > 0 && (
              <>
                <span className="text-subtle">·</span>
                <span className="font-mono text-[12px]">
                  {awake} {awake === 1 ? "instance" : "instances"}
                </span>
              </>
            )}
            <span className="text-subtle">·</span>
            <span className="truncate font-mono text-[12px] text-subtle">{sourceLabel(service.source)}</span>
            <span className="text-subtle">·</span>
            <span className="font-mono text-[12px] text-subtle">{service.run.type}</span>
            {env?.next_run_at && (
              <>
                <span className="text-subtle">·</span>
                <span className="text-[12px] text-muted" title={new Date(env.next_run_at).toISOString()}>
                  next run {clock(env.next_run_at, true)} ({until(env.next_run_at)})
                </span>
              </>
            )}
          </p>
          <p className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px]">
            {env?.url && (
              <a href={env.url} target="_blank" rel="noreferrer" className="inline-flex min-h-6 items-center gap-1 font-mono text-[12.5px] text-accent hover:underline">
                {hostOf(env.url)} <ExternalLink className="size-3.5" />
              </a>
            )}
            {localUrl && (
              <a href={localUrl} target="_blank" rel="noreferrer" className="inline-flex min-h-6 items-center gap-1 font-mono text-[12.5px] text-muted hover:text-fg" title="The service's own port on this machine">
                :{env!.port} <ExternalLink className="size-3.5" />
              </a>
            )}
            {env?.region && <span className="font-mono text-[12px] text-subtle">{regionLine(env)}</span>}
          </p>
        </div>
        <label className="flex items-center gap-2 text-[12px] text-subtle">
          Environment
          <select
            value={envName}
            onChange={(e) => (e.target.value === NEW_ENV ? setAdding(true) : go({ env: e.target.value }))}
            className="rounded-lg border border-line bg-panel px-2.5 py-1.5 font-mono text-[12px] text-fg outline-none focus:border-line-2"
          >
            {(service.environments.some((e) => e.name === envName) ? service.environments : [...service.environments, { name: envName }]).map((e) => (
              <option key={e.name} value={e.name}>
                {e.name}
              </option>
            ))}
            <option value={NEW_ENV}>+ New environment…</option>
          </select>
        </label>
      </div>
      {opts && !upload && (
        <form
          className="rise mt-3 flex flex-wrap items-end gap-3 rounded-xl border border-line bg-panel px-4 py-3"
          onSubmit={async (e) => {
            e.preventDefault();
            const built = service.source.kind === "repo" || service.source.kind === "git";
            const body: NewDeploy = {
              ...(built && rev.trim() ? { revision: rev.trim() } : {}),
              ...(!built && image.trim() ? { image: image.trim() } : {}),
              ...(note.trim() ? { message: note.trim() } : {}),
              ...(noTraffic ? { no_traffic: true } : {}),
              ...(built && noCache ? { no_cache: true } : {}),
            };
            if (await deploy(body)) {
              setOpts(false);
              setRev("");
              setImage("");
              setNote("");
            }
          }}
        >
          {(service.source.kind === "repo" || service.source.kind === "git") && (
            <label className="flex flex-col gap-1 text-[12px] text-muted">
              Revision
              <input value={rev} onChange={(e) => setRev(e.target.value)} placeholder="the branch's head; or a branch, tag or commit" spellCheck={false} className={`${input} w-56 font-mono text-[12px]`} />
            </label>
          )}
          {service.source.kind === "image" && (
            <label className="flex flex-col gap-1 text-[12px] text-muted" title="This deploy only: the service's image stays as Settings has it">
              Image
              <input value={image} onChange={(e) => setImage(e.target.value)} placeholder={service.source.image} spellCheck={false} className={`${input} w-72 font-mono text-[12px]`} />
            </label>
          )}
          <label className="flex flex-col gap-1 text-[12px] text-muted">
            Message
            <input value={note} onChange={(e) => setNote(e.target.value)} placeholder={service.source.kind === "repo" ? "the commit's subject" : "what this deploy is"} maxLength={500} className={`${input} w-64 text-[12px]`} />
          </label>
          <label className="inline-flex items-center gap-1.5 pb-2 text-[12px] text-muted" title="Built and health-checked at its own URL; put it live from the deployments list">
            <input type="checkbox" checked={noTraffic} onChange={(e) => setNoTraffic(e.target.checked)} />
            No traffic (try it first)
          </label>
          {(service.source.kind === "repo" || service.source.kind === "git") && (
            <label className="inline-flex items-center gap-1.5 pb-2 text-[12px] text-muted" title="No cached layer; base images pulled again">
              <input type="checkbox" checked={noCache} onChange={(e) => setNoCache(e.target.checked)} />
              Without the cache
            </label>
          )}
          <button type="submit" className={primary} disabled={busy}>
            Deploy
          </button>
          <button type="button" className={btn} onClick={() => setOpts(false)}>
            Cancel
          </button>
        </form>
      )}
      {adding && (
        <NewEnvironment
          repo={service.source.kind === "repo" || service.source.kind === "git"}
          envs={service.environments.map((e) => e.name)}
          busy={busy}
          onCancel={() => setAdding(false)}
          onCreate={async (name, branch, variablesFrom, everyService) => {
            const body = { branch, ...(variablesFrom ? { variables_from: variablesFrom } : {}) };
            const made = await runner.run("environment", async () => {
              if (!everyService) return appsApi.putEnvironment(service.id, name, body);
              // Each service's own call (each allowed or refused on its own): what didn't get it is said.
              const all = await appsApi.services(service.project);
              const done = await Promise.allSettled(all.map((s) => appsApi.putEnvironment(s.id, name, body)));
              const failed = done.flatMap((r, i) => (r.status === "rejected" ? [`${all[i].name}: ${r.reason instanceof Error ? r.reason.message : String(r.reason)}`] : []));
              if (failed.length) throw new Error(`${failed.length} of ${all.length} services didn't get ${name}: ${failed.join("; ")}`);
              return done;
            });
            if (made) {
              setAdding(false);
              go({ env: name });
            }
          }}
        />
      )}

      <RunnerError runner={runner} project={service.project} />
      {env && <Conditions service={service} env={env} runner={runner} go={go} />}
      {env && <RedeployBanner service={service.id} env={env} runner={runner} onRedeploy={redeploy} deploying={!!data.deploys?.[0] && isPending(data.deploys[0].status)} />}
      {env?.notices?.length ? (
        <div role="status" className="rise mt-4 flex flex-wrap items-start gap-x-3 gap-y-1 rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          <span className="font-medium">Re-save these references</span>
          <ul className="min-w-0 flex-1 text-muted">
            {env.notices.map((n) => (
              <li key={n} className="break-words">
                {n}
              </li>
            ))}
          </ul>
          <button type="button" className={btn} onClick={() => go({ tab: "variables" })}>
            Variables
          </button>
        </div>
      ) : null}
      {env?.crash_loop && (
        <div role="alert" className="rise mt-4 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-xl border border-danger/40 bg-danger/[0.06] px-4 py-3 text-[13px]">
          <span className="font-medium text-danger">Crashing</span>
          <span className="min-w-0 flex-1 text-muted">
            {env.crash_loop.crashes} times in the last 10 minutes; the last at {clock(env.crash_loop.last_at)}, because {env.crash_loop.last_error}.
          </span>
          <button type="button" className={btn} onClick={() => go({ tab: "logs" })}>
            See the logs
          </button>
          {previous && (
            <button
              type="button"
              className={btn}
              disabled={busy}
              title="Run the deployment live before this one again (its image: no build, its variables)"
              onClick={async () => {
                // What it goes back to, by its commit and message, asked first: its variables come back too.
                if (await confirmAction(`Roll ${envName} back to ${deployLabel(previous)}? Its image runs again with its variables as they were.`, { action: "Roll back" }))
                  void runner.run("rollback", () => appsApi.rollbackPrevious(service.id, envName));
              }}
            >
              <RotateCw className="size-3.5" /> Roll back
            </button>
          )}
        </div>
      )}

      {env?.canary && (
        <div role="status" className="rise mt-4 flex flex-wrap items-center gap-x-3 gap-y-1 rounded-xl border border-line bg-panel px-4 py-3 text-[13px]">
          <span className="flex items-center gap-2 font-medium">
            <span className="size-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
            Rolling out
          </span>
          <span className="min-w-0 flex-1 text-muted">
            {env.canary.deployment.slice(-6)} takes {env.canary.share}% of requests;{" "}
            {env.canary.waiting ? "its step passed, and it waits for you (it still rolls back by itself on 5xx)." : "it rolls back by itself if it answers more 5xx than allowed."}
          </span>
          {env.canary.waiting && (
            <>
              <button type="button" className={btn} disabled={busy} onClick={() => runner.run("advance", () => appsApi.rollout(service.id, envName, env.canary!.deployment, "advance", env.canary!.share))}>
                Next step
              </button>
              <button type="button" className={btn} disabled={busy} onClick={() => runner.run("all", () => appsApi.rollout(service.id, envName, env.canary!.deployment, "all", env.canary!.share))}>
                Put it all live
              </button>
            </>
          )}
          <button
            type="button"
            className={btn}
            disabled={busy}
            onClick={() => runner.run("cancel", async () => {
              const d = env.canary!.deployment;
              // A rollout waiting for a person is stopped there; one in its timed step, cancelled.
              if (env.canary!.waiting) await appsApi.rollout(service.id, envName, d, "abort");
              else await appsApi.cancel(service.id, envName, d);
            })}
          >
            Roll back
          </button>
        </div>
      )}

      {env && <PreviewSeedCard service={service.id} env={env} onChanged={refresh} />}

      {tab !== "deployments" && <DeployStrip latest={data.deploys?.[0] ?? null} live={env?.active?.id ?? null} onOpen={() => go({ tab: "deployments" })} />}

      <nav className="mt-6 flex gap-1 overflow-x-auto scroll-fade-x border-b border-line [scrollbar-width:none]" aria-label="Service">
        {SERVICE_TABS.filter((t) => (t !== "code" || isFunction) && (t !== "data" || hasData)).map((t) => (
          <button
            key={t}
            onClick={() => go({ tab: t })}
            aria-current={t === tab ? "page" : undefined}
            className={`relative shrink-0 px-2.5 pt-1 pb-2.5 text-[13px] transition-colors ${t === tab ? "text-fg" : "text-muted hover:text-fg"}`}
          >
            {TAB_LABEL[t]}
            {t === "variables" && env?.needs_deploy && <i className="ml-1.5 inline-block size-1.5 rounded-full bg-accent align-middle" aria-label="needs a deploy" />}
            <span className={`absolute inset-x-1.5 -bottom-px h-[1.5px] rounded-full bg-fg transition-opacity duration-150 ${t === tab ? "opacity-100" : "opacity-0"}`} />
          </button>
        ))}
      </nav>

      <div key={`${tab}:${envName}`} className="rise mt-5">
        <Suspense fallback={<SkeletonPanel rows={6} />}>
          {data.envError && tab !== "settings" ? (
            <LoadError what={`the ${envName} environment`} error={data.envError} onRetry={refresh} className="" />
          ) : !env && tab !== "settings" ? (
            <p className="text-[13px] text-muted">
              {service.source.kind === "upload" ? (
                <>
                  Nothing's deployed to {envName} yet. From the app's directory, run <code className="font-mono text-fg">roll up -s {service.name}{envName !== PRODUCTION ? ` -e ${envName}` : ""}</code>.
                </>
              ) : (
                <>Nothing's deployed to {envName} yet. Deploy builds the source and rolls it out here.</>
              )}
            </p>
          ) : tab === "deployments" && data.deploysError ? (
            <LoadError what="deployments" error={data.deploysError} onRetry={refresh} className="" />
          ) : tab === "code" && isFunction ? (
            <FunctionCode service={service.id} env={envName} latest={data.deploys?.[0] ?? null} scheduled={service.run.type === "cron"} onSaved={refresh} />
          ) : tab === "deployments" || tab === "code" ? (
            <Deployments service={service.id} name={service.name} env={env!} deploys={data.deploys} runner={runner} own={service.run.type === "web" && !(service.run.volume && !service.run.volume.shared)} upload={service.source.kind === "upload"} explains={service.source.kind === "repo"} />
          ) : tab === "data" ? (
            hasData ? (
              <DataTab service={service.id} env={envName} template={service.template} postgres={linkedPostgres(service, env)} view={dataView} onView={dataUrl} />
            ) : (
              <p className="text-[13px] text-muted">Only a database made from a template, or a service that links a roll Postgres, has a Data tab: an app&apos;s own rows are its own to show.</p>
            )
          ) : tab === "logs" ? (
            <RuntimeLogs service={service.id} project={service.project} env={envName} retentionDays={env?.log_retention_days ?? 7} initialFilter={logQuery} initialDays={Number(logBack) || undefined} onSearch={logUrl} onGroup={() => go({ tab: "metrics" })} />
          ) : tab === "metrics" ? (
            <MetricsTab service={service.id} env={envName} memoryMb={service.run.memory_mb} maxInstances={service.run.max_instances} cpus={service.run.cpu} latencyTarget={service.run.latency_target_ms} />
          ) : tab === "variables" ? (
            <VariablesTab service={service.id} project={service.project} env={env!} envs={service.environments.map((e) => e.name).filter((n) => n !== env!.name)} runner={runner} onRedeploy={redeploy} />
          ) : tab === "jobs" ? (
            <JobsTab service={service.id} env={envName} runner={runner} cron={service.run.type === "cron"} schedules={service.run.schedules ?? []} states={env?.schedules} />
          ) : tab === "shell" ? (
            <ShellTab service={service.id} env={envName} instances={env?.instances} />
          ) : tab === "domains" ? (
            <DomainsTab service={service.id} env={env!} runner={runner} />
          ) : tab === "usage" ? (
            <UsageTab service={service.id} env={envName} prices={overview?.prices ?? null} />
          ) : tab === "events" ? (
            <div className="space-y-6">
              <FormsPanel service={service.id} env={envName} runner={runner} />
              <EventsTab service={service.id} changed={`${data.deploys?.[0]?.id ?? ""}:${data.deploys?.[0]?.status ?? ""}:${env?.state ?? ""}`} />
            </div>
          ) : (
            <SettingsTab
              service={service}
              env={env}
              prices={overview?.prices ?? null}
              onEnvDeleted={() => go({ env: PRODUCTION })}
              projectName={project?.name ?? service.project}
              runner={runner}
              onDeleted={() => {
                workspace.forget("service", service.id);
                void navigate({ href: project ? `/dashboard/projects/${encodeURIComponent(project.id)}` : "/dashboard" });
              }}
            />
          )}
        </Suspense>
      </div>
    </AppShell>
  );
}
