import { HorizonMark } from "@roll/brand";
import { Check, CircleHelp, ExternalLink, Pin, PinOff, Rocket, RotateCcw, X } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { appsApi, FUNCTION_ROUTES, runFunctions, deploymentUrl, followChanges, followLog, formatMs, isPending, readProvenance, shortSha, stepDurations, TRIGGER_LABEL, type BuildStep, type Deployment, type DeployStatus, type DeployCommits, type Environment, type Explanation, type LogLine, type Provenance as BuildProvenance, type ProvenanceEnvelope, type ScanSummary, type Vulnerability } from "@/lib/apps-api";
import { btn, Connecting, CopyButton, LoadError, panel, pressable, useCopy } from "../ui";
import { PlanDetails } from "./plan-details";
import { usePageVisible } from "./live";
import { clock, DeployBadge, LogView, message, since, SureButton, type Runner } from "./shared";
import { FolderDeploy } from "./folder-deploy";
import { RollbackConfirm } from "./rollback-confirm";

/** The API's page of deployments. */
const PAGE = 100;

const MAX_LINES = 5000;

/** A deployment's build log: followed live while it's on its way, read once after. */
function useBuildLog(service: string, env: string, d: Deployment) {
  const [lines, setLines] = useState<LogLine[]>([]);
  const [error, setError] = useState<string | null>(null);
  const pending = isPending(d.status);
  useEffect(() => {
    setError(null);
    if (!pending) {
      let live = true;
      appsApi.buildLog(service, env, d.id, { tail: MAX_LINES }).then(
        (l) => live && setLines(l),
        (e: unknown) => live && setError(e instanceof Error ? e.message : String(e)),
      );
      return () => {
        live = false;
      };
    }
    return followLog(
      { build: { service, env, deployment: d.id } },
      {
        tail: MAX_LINES,
        onReset: () => setLines([]),
        onLine: (l) => setLines((ls) => (ls.length >= MAX_LINES ? [...ls.slice(1 - MAX_LINES), l] : [...ls, l])),
      },
    );
  }, [service, env, d.id, pending]);
  return { lines, error };
}

/** Deployments, newest first: the active one marked, rollback and cancel per row, the build log of the one open. */
export function Deployments({
  service,
  env,
  deploys,
  runner,
  own = false,
  upload = false,
  explains = false,
  name,
}: {
  service: string;
  /** Its name, as `roll up -s` takes it (the id otherwise). */
  name?: string;
  env: Environment;
  deploys: Deployment[] | null;
  /** Its deployments have their own URLs (a web service without a volume). */
  own?: boolean;
  runner: Runner;
  /** An upload service: a folder dropped here deploys it. */
  upload?: boolean;
  /** It deploys from a roll code repo, whose owner's model explains a failure. */
  explains?: boolean;
}) {
  const [open, setOpen] = useState<string | null>(null);
  // A rollback brings its variables back as they were (Heroku's, Railway's), unless they're kept
  // as they are now: after a leaked secret's rotation, the old value must not come back.
  const [keepVars, setKeepVars] = useState(false);
  // The deployment whose rollback confirm is open (what rolls back, and its data with it).
  const [confirming, setConfirming] = useState<string | null>(null);
  // Pages past the newest 100, loaded on asking (the newest keep refreshing above them).
  const [older, setOlder] = useState<Deployment[]>([]);
  const [more, setMore] = useState<"idle" | "loading" | "done">("idle");
  useEffect(() => {
    setOlder([]);
    setMore("idle");
  }, [service, env.name]);
  // Once older pages are open, a deployment that new ones push out of the newest 100 stays (kept
  // here), so the list has no gap between the two.
  useEffect(() => {
    if (!deploys || !older.length) return;
    setOlder((o) => {
      const have = new Set(o.map((d) => d.id));
      const fell = deploys.filter((d) => !have.has(d.id));
      return fell.length ? [...o, ...fell] : o;
    });
  }, [deploys, older.length]);
  const list = useMemo(() => {
    if (!deploys) return null;
    const fresh = new Map(deploys.map((d) => [d.id, d]));
    const all = [...deploys, ...older.filter((d) => !fresh.has(d.id))];
    return all.sort((a, b) => b.created_at - a.created_at || (a.id < b.id ? 1 : -1));
  }, [deploys, older]);
  const [olderError, setOlderError] = useState<string | null>(null);
  const loadOlder = async () => {
    const last = list?.at(-1);
    if (!last) return;
    setMore("loading");
    setOlderError(null);
    try {
      const page = await appsApi.deploys(service, env.name, last.created_at);
      setOlder((o) => [...o, ...page]);
      setMore(page.length < PAGE ? "done" : "idle");
    } catch (e) {
      setOlderError(message(e));
      setMore("idle");
    }
  };
  // Narrowed by state or a word of its message or commit: the API's page of matches, in place of
  // the list until cleared.
  const [status, setStatus] = useState<DeployStatus | "">("");
  const [q, setQ] = useState("");
  const [filtered, setFiltered] = useState<Deployment[] | null>(null);
  // A search that failed says so, never "no matches".
  const [filterError, setFilterError] = useState<string | null>(null);
  const [filterTry, setFilterTry] = useState(0);
  useEffect(() => {
    setFilterError(null);
    if (!status && !q.trim()) return setFiltered(null);
    let live = true;
    const t = setTimeout(() => {
      appsApi.deploys(service, env.name, undefined, { ...(status ? { status } : {}), ...(q.trim() ? { q: q.trim() } : {}) }).then(
        (d) => live && setFiltered(d),
        (e: unknown) => {
          if (!live) return;
          setFiltered([]);
          setFilterError(message(e));
        },
      );
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [service, env.name, status, q, deploys, filterTry]);
  const rows = filtered ?? list;
  // The newest opens by itself, so a deploy that just started shows its build.
  const shown = rows?.find((d) => d.id === open) ?? rows?.[0] ?? null;
  const activeId = env.active?.id ?? null;
  const now = Date.now();

  if (deploys === null) return <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading deployments…" /></div>;
  if (deploys.length === 0)
    return (
      <section className={`${panel} flex flex-col items-start gap-2 p-6`}>
        <HorizonMark state="sleep" size={32} />
        <h2 className="text-[15px] font-medium">Nothing deployed to {env.name} yet</h2>
        <p className="text-[13px] text-muted">Deploy builds the service's source and rolls it out here. Upload services deploy with <code className="font-mono text-fg">roll up -s {name ?? service}{env.name !== "production" ? ` -e ${env.name}` : ""}</code>{upload ? ", or a folder dropped below" : ""}.</p>
        {upload && (
          <div className="mt-2 w-full">
            <FolderDeploy service={service} env={env.name} onDeployed={(d) => void runner.run("upload", async () => d)} />
          </div>
        )}
      </section>
    );

  return (
    <div className="space-y-4">
    {upload && <FolderDeploy service={service} env={env.name} onDeployed={(d) => void runner.run("upload", async () => d)} />}
    <div className="grid gap-4 lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)]">
      <section className={`${panel} overflow-hidden`}>
        <div className="flex items-center gap-2 border-b border-line px-4 py-2">
          <select value={status} onChange={(e) => setStatus(e.target.value as DeployStatus | "")} aria-label="State" className="h-7 rounded-md border border-line bg-panel px-1.5 text-[12px] outline-none focus-visible:border-line-2">
            <option value="">every state</option>
            <option value="failed">failed</option>
            <option value="active">live</option>
            <option value="ready">ready</option>
            <option value="inactive">replaced</option>
            <option value="canceled">canceled</option>
          </select>
          <input value={q} onChange={(e) => setQ(e.target.value)} placeholder="message or commit" aria-label="Search deploys" className="h-7 min-w-0 flex-1 rounded-md border border-line bg-panel px-2 text-[12px] outline-none" />
        </div>
        <label className="flex items-center gap-1.5 border-b border-line px-4 py-2 text-[12px] text-muted" title="Off: a rollback brings the variables back as they were when it was live">
          <input type="checkbox" checked={keepVars} onChange={(e) => setKeepVars(e.target.checked)} />
          Rollbacks keep today's variables
        </label>
        {filterError && <LoadError what="the matching deployments" error={filterError} onRetry={() => setFilterTry((n) => n + 1)} className="border-b border-line px-4 py-3" />}
        <ul className="divide-y divide-line">
          {rows!.map((d) => {
            const active = d.id === activeId;
            const selected = shown?.id === d.id;
            // Built, waiting for its leader's release of the same push before it goes live.
            const waiting = d.status === "ready" && d.release?.state === "waiting" ? d.release : null;
            return (
              <li key={d.id}>
                {/* The whole row opens it for a pointer; its message is the button keyboards and screen
                    readers use (a row holding buttons can't itself be one). */}
                <div {...pressable(() => setOpen(d.id))} className={`group flex cursor-pointer items-start gap-3 px-4 py-3 transition-colors max-sm:flex-col max-sm:gap-2 focus-within:bg-fg/[0.04] ${selected ? "bg-fg/[0.05]" : "hover:bg-fg/[0.03]"}`}>
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                      <DeployBadge status={d.status} />
                      {active && <span className="rounded border border-accent/40 px-1.5 font-mono text-[10.5px] text-accent">live</span>}
                      <span className="text-[11.5px] text-subtle">
                        {TRIGGER_LABEL[d.trigger]}
                        {d.actor && (d.actor.startsWith("git:") ? <span title="The commit's author, as the commit says"> by {d.actor.slice(4)}</span> : <> by {d.actor}</>)}
                      </span>
                      {d.revision && <span className="font-mono text-[11.5px] text-muted">{shortSha(d.revision)}</span>}
                    </div>
                    <button type="button" aria-pressed={selected} onClick={() => setOpen(d.id)} className="mt-1 block min-h-6 w-full truncate text-left text-[13px] outline-none focus-visible:underline">
                      {d.message || (d.rollback_of ? `Roll back to ${d.rollback_of}` : <span className="text-muted">No message</span>)}
                    </button>
                    {/* One line that wraps between figures, never inside one ("ready in 2.3 s"). */}
                    <p className="mt-0.5 flex flex-wrap gap-x-2 gap-y-0.5 font-mono text-[11px] text-subtle [&>span]:whitespace-nowrap">
                      <span title={clock(d.created_at, true)}>{since(d.created_at, now)}</span>
                      {d.ready_ms != null && <span>ready in {formatMs(d.ready_ms)}</span>}
                      {d.image_bytes != null && (
                        <span className={d.image_bytes >= 2 ** 30 ? "text-muted" : undefined} title="Its image's size: a smaller one starts faster">
                          {d.image_bytes >= 2 ** 30 ? `${(d.image_bytes / 2 ** 30).toFixed(1)} GB` : `${Math.round(d.image_bytes / 2 ** 20)} MB`}
                        </span>
                      )}
                      {d.vulnerabilities && !d.vulnerabilities.error && d.vulnerabilities.critical + d.vulnerabilities.high > 0 && (
                        <span className={d.vulnerabilities.critical ? "text-danger" : "text-muted"} title="Known vulnerabilities in its image">
                          {worst(d.vulnerabilities)}
                        </span>
                      )}
                      <span title={d.id} className="min-w-0 truncate">{d.id}</span>
                    </p>
                    {waiting && (
                      <p className="mt-1 text-[12px] text-muted" title={`It goes live once ${waiting.leader_name}'s deployment ${waiting.leader} has passed its pre-deploy and gone live`}>
                        Waiting for {waiting.leader_name}'s release
                      </p>
                    )}
                    {d.error && <p className="mt-1 line-clamp-2 text-[12px] text-danger">{d.error}</p>}
                    {d.fix && <p className="mt-1 text-[12px] text-muted">How to fix it: {d.fix}</p>}
                    {d.error_detail && <p className="mt-1 line-clamp-3 break-words font-mono text-[11.5px] text-muted">{d.error_detail}</p>}
                  </div>
                  <div className="flex shrink-0 gap-1" onClick={(e) => e.stopPropagation()}>
                    {d.image && !d.pruned_at && !isPending(d.status) && (
                      <button
                        className={`${btn} ${d.pinned_at ? "" : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 max-md:opacity-100"}`}
                        disabled={runner.busy !== null}
                        aria-pressed={!!d.pinned_at}
                        onClick={() => runner.run(`pin:${d.id}`, () => appsApi.pin(service, env.name, d.id, !d.pinned_at))}
                        title={d.pinned_at ? "Pinned: never pruned, always one rollback away. Unpin" : "Keep it from pruning, so rolling back to it stays instant"}
                      >
                        {d.pinned_at ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />} {d.pinned_at ? "Pinned" : "Pin"}
                      </button>
                    )}
                    {(isPending(d.status) || waiting) && (
                      <button
                        className={btn}
                        disabled={runner.busy !== null}
                        onClick={() => runner.run(`cancel:${d.id}`, () => appsApi.cancel(service, env.name, d.id))}
                        title="Stop this deploy"
                      >
                        <X className="size-3.5" /> Cancel
                      </button>
                    )}
                    {own && d.image && d.status !== "removed" && !isPending(d.status) && !waiting && (
                      <a
                        href={deploymentUrl(env.url, d.id) ?? undefined}
                        target="_blank"
                        rel="noreferrer"
                        className={`${btn} ${d.status === "ready" ? "" : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 max-md:opacity-100"}`}
                        title="This deployment at its own URL, whatever is live"
                      >
                        <ExternalLink className="size-3.5" /> Open
                      </a>
                    )}
                    {d.status === "ready" && (env.approvals ?? 0) > 0 && (
                      <button
                        className={btn}
                        disabled={runner.busy !== null}
                        onClick={() => runner.run(`approve:${d.id}`, () => appsApi.approve(service, env.name, d.id))}
                        title={`Approve putting it live: ${env.name} needs ${env.approvals} approval(s) from people other than who started it, and the last one puts it live`}
                      >
                        <Check className="size-3.5" /> Approve
                      </button>
                    )}
                    {!active && !isPending(d.status) && !waiting && d.image && !d.pruned_at && d.status !== "removed" && d.status === "ready" && (
                      <SureButton
                        className={btn}
                        disabled={runner.busy !== null}
                        sure={`Sure? Put it live in ${env.name}`}
                        onSure={() => runner.run(`rollback:${d.id}`, () => appsApi.rollback(service, env.name, d.id, keepVars))}
                        title="Run this deployment's image, without a build"
                      >
                        <Rocket className="size-3.5" /> Put live
                      </SureButton>
                    )}
                    {!active && !isPending(d.status) && !waiting && d.image && !d.pruned_at && d.status !== "removed" && d.status !== "ready" && (
                      <button
                        type="button"
                        className={`${btn} ${confirming === d.id ? "" : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 max-md:opacity-100"}`}
                        disabled={runner.busy !== null}
                        aria-expanded={confirming === d.id}
                        onClick={() => setConfirming(confirming === d.id ? null : d.id)}
                        title={keepVars ? "Run this deployment's image and settings again, without a build, with today's variables (the volume stays)" : "Run this deployment's image and settings again, without a build, with its variables as they were then (the volume stays)"}
                      >
                        <RotateCcw className="size-3.5" /> Roll back
                      </button>
                    )}
                  </div>
                </div>
                {confirming === d.id && <RollbackConfirm service={service} env={env.name} d={d} keepVars={keepVars} runner={runner} onClose={() => setConfirming(null)} />}
              </li>
            );
          })}
        </ul>
        {!filtered && olderError && <LoadError what="older deployments" error={olderError} onRetry={() => void loadOlder()} className="border-t border-line px-4 py-2.5" />}
        {!filtered && !olderError && deploys.length >= PAGE && more !== "done" && (
          <div className="border-t border-line px-4 py-2.5">
            <button type="button" className={btn} disabled={more === "loading"} onClick={() => void loadOlder()}>
              {more === "loading" ? <span className="shimmer">Loading…</span> : "Older deployments"}
            </button>
          </div>
        )}
      </section>
      {shown && <BuildLog key={shown.id} service={service} env={env.name} d={shown} explains={explains} />}
    </div>
    </div>
  );
}

/** The open deployment's own GET (its steps with their times, its build's steps); polled while it's on its way. */
function useFull(service: string, env: string, d: Deployment) {
  const [full, setFull] = useState<Deployment | null>(null);
  const pending = isPending(d.status);
  const visible = usePageVisible();
  useEffect(() => {
    let live = true;
    const load = () => appsApi.deployment(service, env, d.id).then((x) => live && setFull(x), () => {});
    void load();
    // A deploy's steps are ticks on the service's change stream; a slow poll is the safety net.
    const stop = pending && visible ? followChanges(service, { onChange: () => void load() }) : undefined;
    const t = pending && visible ? setInterval(load, 15000) : undefined;
    return () => {
      live = false;
      stop?.();
      if (t) clearInterval(t);
    };
  }, [service, env, d.id, pending, visible]);
  return full;
}

/** A folder upload's files as deployed, or a static build's as served (Vercel's Source and Output
 *  tabs): listed on opening, one shown on asking. */
function Source({ which, service, env, d }: { which: "source" | "output"; service: string; env: string; d: Deployment }) {
  const [files, setFiles] = useState<{ path: string; bytes: number; link?: string }[] | null>(null);
  const [shown, setShown] = useState<{ path: string; text?: string; bytes: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () => {
    if (files) return;
    (which === "source" ? appsApi.source(service, env, d.id) : appsApi.output(service, env, d.id)).then(
      (s) => setFiles(s.files ?? []),
      (e: unknown) => setError(e instanceof Error ? e.message : String(e)),
    );
  };
  const open = (path: string) =>
    (which === "source" ? appsApi.sourceFile(service, env, d.id, path) : appsApi.output(service, env, d.id, path)).then(
      (f) => setShown({ path, bytes: f.bytes ?? 0, text: f.text }),
      (e: unknown) => setError(e instanceof Error ? e.message : String(e)),
    );
  return (
    <details className="mb-2 rounded-lg border border-line bg-panel text-[11.5px]" onToggle={(e) => (e.currentTarget as HTMLDetailsElement).open && load()}>
      <summary className="cursor-pointer px-3 py-2 text-fg">{which === "source" ? "Source" : "Output"}</summary>
      <div className="border-t border-line px-3 py-2">
        {error && <p className="text-danger">{error}</p>}
        {!files && !error && <div className="text-muted"><Connecting shape="lines" rows={2} label="Reading…" /></div>}
        {files && (
          <div className="grid gap-2 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
            <ul className="max-h-64 overflow-auto font-mono">
              {files.map((f) => (
                <li key={f.path}>
                  <button type="button" className={`w-full truncate text-left hover:text-fg ${shown?.path === f.path ? "text-fg" : "text-muted"}`} onClick={() => void open(f.path)} title={f.link ? `→ ${f.link}` : `${f.bytes} bytes`}>
                    {f.path}
                  </button>
                </li>
              ))}
            </ul>
            {shown && (
              <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded-md bg-bg p-2 font-mono text-[11px] text-muted">{shown.text ?? `${shown.bytes} bytes, not shown (binary, or over 1 MiB)`}</pre>
            )}
          </div>
        )}
      </div>
    </details>
  );
}

/** A build's time by step (Vercel's, Netlify's): each step's share of the slowest, which its cache answered. */
function BuildSteps({ steps }: { steps: BuildStep[] }) {
  const ran = steps.filter((s) => !s.cached);
  const total = ran.reduce((t, s) => t + (s.ms ?? 0), 0);
  const most = Math.max(1, ...steps.map((s) => s.ms ?? 0));
  return (
    <details className="mb-2 rounded-lg border border-line bg-panel text-[11.5px]">
      <summary className="flex cursor-pointer items-center gap-2 px-3 py-2 text-muted">
        <span className="text-fg">Build steps</span>
        <span>
          {steps.length} · {steps.length - ran.length} cached
        </span>
        <span className="ml-auto font-mono tabular-nums">{formatMs(total)} running</span>
      </summary>
      <ol className="space-y-1 border-t border-line px-3 py-2" aria-label="Build steps">
        {steps.map((s, i) => (
          <li key={i} className="grid grid-cols-[minmax(0,1fr)_6rem_4.5rem] items-center gap-3">
            <span className={`truncate font-mono ${s.failed ? "text-danger" : s.cached ? "text-subtle" : "text-muted"}`} title={s.name}>
              {s.name}
            </span>
            <span className="h-1 overflow-hidden rounded-full bg-line">
              {!s.cached && <span className={`block h-full rounded-full ${s.failed ? "bg-danger" : "bg-fg/60"}`} style={{ width: `${Math.max(2, ((s.ms ?? 0) / most) * 100)}%` }} />}
            </span>
            <span className="text-right font-mono text-subtle tabular-nums">{s.cached ? "cached" : s.failed ? "failed" : s.ms != null ? formatMs(s.ms) : "—"}</span>
          </li>
        ))}
      </ol>
    </details>
  );
}

/** A repo deployment's commits over the live one (Render's deploy view), read once it's opened. */
function useCommits(service: string, env: string, d: Deployment) {
  const [c, setC] = useState<DeployCommits | null>(null);
  useEffect(() => {
    if (!d.revision) return setC(null);
    let live = true;
    appsApi.commits(service, env, d.id).then((x) => live && setC(x), () => live && setC(null));
    return () => {
      live = false;
    };
  }, [service, env, d.id, d.revision, d.status]);
  return c;
}

/** The worst of a scan in a few words: "1 critical, 4 high". */
function worst(s: ScanSummary) {
  return [s.critical && `${s.critical} critical`, s.high && `${s.high} high`].filter(Boolean).join(", ");
}

const SEVERITY_TONE: Record<Vulnerability["severity"], string> = { critical: "text-danger", high: "text-fg", medium: "text-muted", low: "text-subtle", unknown: "text-subtle" };

/** Its image's SBOM (CycloneDX JSON), saved as a file. */
async function downloadSbom(service: string, env: string, dep: string) {
  const body = await appsApi.sbom(service, env, dep);
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([JSON.stringify(body, null, 2)], { type: "application/vnd.cyclonedx+json" }));
  a.download = `${dep}.cdx.json`;
  a.click();
  URL.revokeObjectURL(a.href);
}

/** Its image's known vulnerabilities (Cloud Run's Artifact Analysis), read once opened. */
function Vulnerabilities({ service, env, d }: { service: string; env: string; d: Deployment }) {
  const s = d.vulnerabilities;
  const [items, setItems] = useState<Vulnerability[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const read = () => {
    setFailed(null);
    appsApi.vulnerabilities(service, env, d.id).then(
      (r) => setItems(r.vulnerabilities),
      (e: unknown) => setFailed(message(e)),
    );
  };
  if (!s) return null;
  if (s.error) return <p className="mb-2 text-[12px] text-subtle">Its image's scan didn't finish: {s.error}</p>;
  const total = s.critical + s.high + s.medium + s.low + s.unknown;
  if (!total) return <p className="mb-2 text-[12px] text-subtle">No known vulnerabilities in its image ({s.scanner}, {since(s.scanned_at, Date.now())}).</p>;
  return (
    <details className="mb-2 text-[12px]" onToggle={(e) => (e.currentTarget as HTMLDetailsElement).open && !items && read()}>
      <summary className="cursor-pointer text-muted">
        {total} known {total === 1 ? "vulnerability" : "vulnerabilities"}
        {s.critical + s.high > 0 && <span className={s.critical ? "text-danger" : ""}> ({worst(s)})</span>}, {s.fixable} with a fix · {s.scanner}, {since(s.scanned_at, Date.now())}
        {s.sbom && (
          <button type="button" className="ml-2 text-accent hover:underline" onClick={(e) => { e.preventDefault(); void downloadSbom(service, env, d.id); }}>
            SBOM
          </button>
        )}
      </summary>
      {items === null && failed ? (
        <LoadError what="its vulnerabilities" error={failed} onRetry={read} className="mt-1.5" />
      ) : items === null ? (
        <div className="mt-1.5  text-subtle"><Connecting shape="lines" rows={2} label="Reading…" /></div>
      ) : (
        <ul className="mt-1.5 max-h-72 space-y-1 overflow-y-auto">
          {items.map((v) => (
            <li key={`${v.id}:${v.package}:${v.target}`} className="flex min-w-0 gap-2">
              <span className={`w-14 shrink-0 ${SEVERITY_TONE[v.severity]}`}>{v.severity}</span>
              <span className="w-36 shrink-0 truncate font-mono text-[11.5px]" title={v.title}>
                {v.id}
              </span>
              <span className="min-w-0 flex-1 truncate">
                {v.package} {v.installed}
                {v.fixed ? <span className="text-muted"> → {v.fixed}</span> : <span className="text-subtle"> (no fix yet)</span>}
              </span>
              <span className="hidden shrink-0 truncate text-subtle sm:inline">{v.target}</span>
            </li>
          ))}
        </ul>
      )}
    </details>
  );
}

/**
 * What built its image, from what (`roll apps provenance`): the signed SLSA statement roll made
 * with the build, read once opened. The envelope downloads as it is, to verify with the
 * project's roll key (its settings' Signed images).
 */
function ProvenanceDetails({ service, env, d }: { service: string; env: string; d: Deployment }) {
  const [got, setGot] = useState<{ envelope: ProvenanceEnvelope; says: BuildProvenance | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const load = () => {
    if (got || error) return;
    appsApi.provenance(service, env, d.id).then(
      (envelope) => setGot({ envelope, says: readProvenance(envelope) }),
      (e: unknown) => setError(e instanceof Error ? e.message : String(e)),
    );
  };
  const download = () => {
    if (!got) return;
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([JSON.stringify(got.envelope, null, 2)], { type: "application/json" }));
    a.download = `${d.id}.provenance.json`;
    a.click();
    URL.revokeObjectURL(a.href);
  };
  const p = got?.says;
  const row = "grid gap-x-4 gap-y-0.5 sm:grid-cols-[6.5rem_minmax(0,1fr)]";
  return (
    <details className="mb-2 rounded-lg border border-line bg-panel text-[11.5px]" onToggle={(e) => (e.currentTarget as HTMLDetailsElement).open && load()}>
      <summary className="flex cursor-pointer items-center gap-2 px-3 py-2 text-muted">
        <span className="text-fg">Provenance</span>
        <span>what built its image, from what</span>
      </summary>
      <div className="border-t border-line px-3 py-2.5">
        {error && <p className="text-muted">{error}</p>}
        {!got && !error && <Connecting shape="lines" rows={2} label="Loading its provenance…" />}
        {got && !p && <p className="text-muted">Its statement isn't one this page reads; the envelope is below.</p>}
        {p && (
          <dl className="space-y-1.5">
            {p.subjects.map((s) => (
              <div key={s.sha256} className={row}>
                <dt className="text-subtle">Image</dt>
                <dd className="flex min-w-0 items-start gap-1">
                  <span className="min-w-0 font-mono [overflow-wrap:anywhere]">
                    {s.name}
                    <span className="text-muted">@sha256:{s.sha256}</span>
                  </span>
                  <CopyButton id={`digest:${s.sha256}`} text={`sha256:${s.sha256}`} copied={copied} onCopy={copy} />
                </dd>
              </div>
            ))}
            <div className={row}>
              <dt className="text-subtle">Builder</dt>
              <dd className="min-w-0 truncate font-mono" title={p.buildType}>
                {p.builder}
              </dd>
            </div>
            {(p.source || p.revision) && (
              <div className={row}>
                <dt className="text-subtle">Source</dt>
                <dd className="min-w-0 truncate font-mono">
                  {p.source}
                  {p.revision && <span className="text-muted"> at {p.revision}</span>}
                </dd>
              </div>
            )}
            {p.from.length > 0 && (
              <div className={row}>
                <dt className="text-subtle">Built from</dt>
                <dd className="min-w-0 space-y-0.5 font-mono">
                  {p.from.map((f) => (
                    <span key={f.uri + f.digest} className="block [overflow-wrap:anywhere]">
                      {f.uri} <span className="text-muted">{f.digest}</span>
                    </span>
                  ))}
                </dd>
              </div>
            )}
            {(p.provider || p.dockerfileSha256) && (
              <div className={row}>
                <dt className="text-subtle">Plan</dt>
                <dd className="min-w-0 font-mono [overflow-wrap:anywhere]">
                  {[p.provider, p.framework].filter(Boolean).join(" · ")}
                  {p.dockerfileSha256 && <span className="text-muted"> Dockerfile sha256:{p.dockerfileSha256}</span>}
                </dd>
              </div>
            )}
            {p.variables.length > 0 && (
              <div className={row}>
                <dt className="text-subtle">Build variables</dt>
                <dd className="min-w-0 font-mono [overflow-wrap:anywhere]" title="Their names; a value is never in it">
                  {p.variables.join(" ")}
                </dd>
              </div>
            )}
            {p.finishedOn && (
              <div className={row}>
                <dt className="text-subtle">Built</dt>
                <dd className="font-mono">{p.finishedOn}</dd>
              </div>
            )}
            <div className={row}>
              <dt className="text-subtle">Signed</dt>
              <dd>
                {p.signatures === 1 ? "1 signature" : `${p.signatures} signatures`}, by roll's key for the project
              </dd>
            </div>
          </dl>
        )}
        {got && (
          <p className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-subtle">
            <button type="button" className="text-accent hover:underline" onClick={download}>
              Download the envelope
            </button>
            <span>DSSE; check it with the project's roll key, in its settings' Signed images.</span>
          </p>
        )}
      </div>
    </details>
  );
}

function Commits({ c }: { c: DeployCommits }) {
  if (!c.commits || !c.since) return null;
  if (!c.commits.length) return <p className="mb-2 text-[12px] text-subtle">The same commit as {shortSha(c.since.revision)}.</p>;
  return (
    <details className="mb-2 text-[12px]">
      <summary className="cursor-pointer text-muted">
        {c.commits.length}
        {c.complete ? "" : "+"} {c.commits.length === 1 ? "commit" : "commits"} since {shortSha(c.since.revision)}
        {!c.complete && " (it isn't in this one's history: a rollback, or another branch)"}
      </summary>
      <ul className="mt-1.5 space-y-1">
        {c.commits.map((x) => (
          <li key={x.sha} className="flex min-w-0 gap-2">
            <span className="shrink-0 font-mono text-[11.5px] text-subtle">{shortSha(x.sha)}</span>
            <span className="min-w-0 flex-1 truncate">{x.summary}</span>
            <span className="shrink-0 text-subtle">{x.author}</span>
          </li>
        ))}
      </ul>
    </details>
  );
}

/** A static site's functions, or a service's edge functions, made a service and routed to (`runFunctions`). */
function RunFunctions({ service, env, dirs }: { service: string; env: string; dirs: string[] }) {
  const [state, setState] = useState<{ busy: boolean; done?: string; error?: string }>({ busy: false });
  return (
    <div className="mt-3 flex flex-wrap items-center gap-3 border-t border-line pt-3 text-[12px]">
      <span className="min-w-0 flex-1 text-muted">
        {state.done ?? state.error ?? `Its ${dirs.map((d) => (d === "edge" ? "edge functions" : d)).join(" and ")} run in a service of their own: Run its functions makes it, with their paths sent to it.`}
      </span>
      {!state.done && (
        <button
          type="button"
          className={btn}
          disabled={state.busy}
          onClick={() => {
            setState({ busy: true });
            runFunctions(service, env, dirs).then(
              (s) => setState({ busy: false, done: `${s.name} runs them; ${dirs.map((d) => FUNCTION_ROUTES[d] ?? "its edge functions' paths").join(" and ")} go to it once it's deployed.` }),
              (e: unknown) => setState({ busy: false, error: e instanceof Error ? e.message : String(e) }),
            );
          }}
        >
          Run its functions
        </button>
      )}
    </div>
  );
}

/**
 * "Why did it fail?" (Netlify's, Vercel's): the repo owner's model reads its error, plan and
 * logs. The first answer is kept, so asking again reads it back; "Ask again" is a new (charged)
 * answer. The model's words are shown as text.
 */
function WhyFailed({ service, env, d }: { service: string; env: string; d: Deployment }) {
  const [e, setE] = useState<Explanation | null>(null);
  const [asking, setAsking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ask = async (again: boolean) => {
    setAsking(true);
    setError(null);
    try {
      setE(await appsApi.explain(service, env, d.id, again));
    } catch (x) {
      setError(x instanceof Error ? x.message : String(x));
    } finally {
      setAsking(false);
    }
  };
  return (
    <div className="mb-2 rounded-lg border border-line bg-panel p-3 text-[12.5px]" aria-label="Why it failed">
      {e ? (
        <>
          <p className="font-medium">{e.summary}</p>
          <p className="mt-1 whitespace-pre-wrap text-muted">{e.cause}</p>
          {e.steps.length > 0 && (
            <ol className="mt-2 list-decimal space-y-0.5 pl-5">
              {e.steps.map((s, i) => (
                <li key={i}>{s}</li>
              ))}
            </ol>
          )}
          <p className="mt-2 flex flex-wrap items-center gap-x-2 text-[11px] text-subtle">
            <span className="font-mono">{e.model}</span>
            <span>{e.confidence} confidence</span>
            {e.lines_left_out > 0 && <span>{e.lines_left_out.toLocaleString()} older log lines not read</span>}
            <button type="button" className="ml-auto text-muted hover:text-fg disabled:opacity-50" disabled={asking} onClick={() => void ask(true)}>
              {asking ? <span className="shimmer">Asking…</span> : "Ask again"}
            </button>
          </p>
        </>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <button type="button" className={btn} disabled={asking} onClick={() => void ask(false)} title="Its error, plan and logs, read by the model of the repo's owner (on their usage)">
            <CircleHelp className="size-3.5" /> Why did it fail?
          </button>
          {asking && <span className="shimmer text-muted">Reading its logs…</span>}
        </div>
      )}
      {error && <p className="mt-1 text-danger">{error}</p>}
    </div>
  );
}

export function BuildLog({ service, env, d, explains = false }: { service: string; env: string; d: Deployment; explains?: boolean }) {
  const { lines, error } = useBuildLog(service, env, d);
  const full = useFull(service, env, d);
  const steps = full ? stepDurations(full) : [];
  const commits = useCommits(service, env, d);
  return (
    <section className="min-w-0">
      <div className="mb-2 flex items-center gap-2">
        <h3 className="text-[13px] font-medium">Build log</h3>
        <DeployBadge status={d.status} className="text-[11.5px]" />
        <span className="ml-auto truncate font-mono text-[11px] text-subtle" title={d.image ?? undefined}>
          {d.image ?? ""}
        </span>
      </div>
      {explains && d.status === "failed" && <WhyFailed service={service} env={env} d={d} />}
      {commits && <Commits c={commits} />}
      <Vulnerabilities key={d.id} service={service} env={env} d={d} />
      {steps.length > 0 && (
        <ol className="mb-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11.5px]" aria-label="Steps">
          {steps.map((s, i) => (
            <li key={s.label} className="inline-flex items-center gap-1.5">
              {i > 0 && <span className="text-subtle">→</span>}
              <span className={s.label === "Failed" ? "text-danger" : "text-muted"}>{s.label}</span>
              {s.ms !== null && <span className="font-mono text-subtle tabular-nums">{formatMs(s.ms)}</span>}
            </li>
          ))}
        </ol>
      )}
      {(full?.build_steps?.length ?? 0) > 0 && <BuildSteps steps={full?.build_steps ?? []} />}
      {d.plan && d.image && !d.pruned_at && !isPending(d.status) && <ProvenanceDetails key={`p${d.id}`} service={service} env={env} d={d} />}
      {d.trigger === "upload" && !d.pruned_at && <Source key={`s${d.id}`} which="source" service={service} env={env} d={d} />}
      {d.plan?.provider === "static" && d.image && !d.pruned_at && <Source key={`o${d.id}`} which="output" service={service} env={env} d={d} />}
      <LogView
        lines={lines}
        className="h-[460px]"
        empty={error ? <span className="text-danger">{error}</span> : isPending(d.status) ? <span className="shimmer">Waiting for the build…</span> : "This deployment has no build log (an image runs as it is)."}
      />
      {d.plan && (
        <div className="mt-3 rounded-lg border border-line bg-panel p-3">
          <PlanDetails plan={d.plan} />
          {(d.plan.functions?.length ?? 0) > 0 && <RunFunctions service={service} env={env} dirs={d.plan.functions ?? []} />}
        </div>
      )}
    </section>
  );
}
