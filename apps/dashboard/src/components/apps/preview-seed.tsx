import { ArchiveRestore, ChevronDown, Database, RotateCw, Sprout, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { appsApi, followLog, type Environment, type LogLine, type PreviewSeed } from "@/lib/apps-api";
import { SkeletonLines } from "../loading";
import { btn } from "../ui";
import { LogView, message } from "./shared";

const MAX_LINES = 5000;

/** Each state's word and dot (the accent while it's under way). */
const SEED: Record<PreviewSeed["status"], { label: string; dot: string }> = {
  due: { label: "Due", dot: "bg-subtle" },
  starting: { label: "Starting", dot: "bg-accent pulse-dot" },
  running: { label: "Running", dot: "bg-accent pulse-dot" },
  succeeded: { label: "Seeded", dot: "bg-ok" },
  failed: { label: "Failed", dot: "bg-danger" },
  skipped: { label: "Skipped", dot: "bg-subtle" },
  cancelled: { label: "Cancelled", dot: "bg-subtle" },
};

/** What a state means, when the server gave no reason of its own. */
const MEANS: Partial<Record<PreviewSeed["status"], string>> = {
  due: "It runs once the deploy it waits for is live and its linked databases take connections.",
  succeeded: "It ran once, after the first deploy went live. A data reset runs it again, on fresh data.",
};

/** States "Run seed again" takes (`POST …/preview-seed`). */
const AGAIN = new Set<PreviewSeed["status"]>(["failed", "cancelled", "skipped"]);

/**
 * A preview environment's data (Heroku shows `postdeploy`'s output in a review app, Render its
 * deploy hook): its seed (`run.preview_seed`) and the job's output, run again when it failed, was
 * cancelled or skipped; a template database left out at the deployment's cap; and why a restore
 * into it is refused. Nothing for an environment that has none of these.
 */
export function PreviewSeedCard({ service, env, onChanged }: { service: string; env: Environment; onChanged: () => unknown }) {
  const seed = env.preview_seed;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [said, setSaid] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  if (!seed && !env.left_out && !env.restore_refused) return null;
  const again = async () => {
    setBusy(true);
    setError(null);
    setSaid(null);
    try {
      const r = await appsApi.seedAgain(service, env.name);
      setSaid(r.now ? "it runs now." : "it runs after the next deploy goes live.");
      await onChanged();
    } catch (e) {
      // A 409's own words: a linked database left out, a seed that succeeded, one still running.
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  const s = seed ? SEED[seed.status] : null;
  return (
    <section aria-label="Preview data" className="rise mt-4 rounded-xl border border-line bg-panel text-[13px]">
      {seed && s && (
        <div className="flex flex-wrap items-start gap-x-3 gap-y-2 px-4 py-3">
          <Sprout className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} aria-hidden />
          <div className="min-w-0 flex-1">
            <p className="flex flex-wrap items-center gap-2">
              <span className="font-medium">Preview seed</span>
              <span className="inline-flex items-center gap-1.5 text-[12px] text-muted">
                <i className={`size-1.5 shrink-0 rounded-full ${s.dot}`} />
                {s.label}
              </span>
            </p>
            <p className={`mt-1 text-[12px] ${seed.status === "failed" ? "text-danger" : "text-muted"}`}>{seed.error ?? MEANS[seed.status] ?? "Its own command, once in this preview after its first deploy goes live."}</p>
            {said && (
              <p role="status" className="mt-1 text-[12px] text-fg">
                Due again: {said}
              </p>
            )}
            {error && (
              <p role="alert" className="mt-1 text-[12px] text-danger">
                {error}
              </p>
            )}
          </div>
          <span className="flex shrink-0 items-center gap-2">
            {AGAIN.has(seed.status) && (
              <button type="button" className={btn} disabled={busy} onClick={() => void again()}>
                <RotateCw className={`size-3.5 ${busy ? "animate-spin motion-reduce:animate-none" : ""}`} strokeWidth={1.5} /> Run seed again
              </button>
            )}
            {seed.job && (
              <button type="button" className={btn} aria-expanded={open} onClick={() => setOpen((o) => !o)}>
                Output <ChevronDown className={`size-3.5 transition-transform duration-150 ${open ? "rotate-180" : ""}`} strokeWidth={1.5} />
              </button>
            )}
          </span>
        </div>
      )}
      {seed?.job && open && <SeedOutput service={service} env={env.name} job={seed.job} />}
      {env.left_out && (
        <Note icon={Database} title="Database left out">
          Its deploys are skipped (<span className="font-mono">inactive</span>): {env.left_out}.
        </Note>
      )}
      {env.restore_refused && <Note icon={ArchiveRestore} title="No restores">{env.restore_refused}.</Note>}
    </section>
  );
}

function Note({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children: ReactNode }) {
  return (
    <div className="flex items-start gap-3 border-t border-line px-4 py-3 first:border-t-0">
      <Icon className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} aria-hidden />
      <p className="min-w-0 flex-1 text-[12px] text-muted">
        <span className="mr-2 text-[13px] font-medium text-fg">{title}</span>
        {children}
      </p>
    </div>
  );
}

/** The seed job's log, followed to its end: the jobs tab's viewer. */
function SeedOutput({ service, env, job }: { service: string; env: string; job: string }) {
  const [lines, setLines] = useState<LogLine[]>([]);
  const [connected, setConnected] = useState(false);
  const buffer = useRef<LogLine[]>([]);
  useEffect(() => {
    buffer.current = [];
    setLines([]);
    setConnected(false);
    let pending = false;
    const flush = () => {
      pending = false;
      setLines(buffer.current.slice());
    };
    return followLog(
      { job: { service, env, job } },
      {
        tail: 2000,
        onOpen: (o) => o && setConnected(true),
        onEnd: () => setConnected(true),
        onReset: () => {
          buffer.current = [];
          flush();
        },
        onLine: (l) => {
          buffer.current.push(l);
          if (buffer.current.length > MAX_LINES) buffer.current.splice(0, buffer.current.length - MAX_LINES);
          if (!pending) {
            pending = true;
            requestAnimationFrame(flush);
          }
        },
      },
    );
  }, [service, env, job]);
  return (
    <div className="border-t border-line">
      {connected || lines.length ? (
        <LogView lines={lines} empty={<span className="text-muted">No output.</span>} className="h-[260px]" />
      ) : (
        <div className="px-4 py-3">
          <SkeletonLines rows={3} />
        </div>
      )}
    </div>
  );
}
