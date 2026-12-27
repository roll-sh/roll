import { ArrowRight, ExternalLink, Flame, RotateCw, ShieldAlert, Snowflake, Square } from "lucide-react";
import { Suspense, useCallback, useEffect, useMemo, useState } from "react";
import { shown } from "@/lib/shown";
import { Link } from "@/components/link";
import { runHref } from "@/components/repo/paths";
import { codeApi, type Change, type Receipt, type Run } from "@/lib/code-api";
import { type CheckRow } from "@/lib/ci";
import { safeHref } from "@/lib/ci-log";
import { actionRefusal, decisionWords, formatMs, isLive, outcomeWords, runActions, runDuration, type Tone } from "@/lib/ci-runs";
import { onDemand } from "../on-demand";
import { btn } from "../ui";
import { LogExcerpt } from "./ci-log-view";
import { CheckIcon } from "./shared";

export const TONE: Record<Tone, string> = { ok: "text-ok", danger: "text-danger", busy: "text-accent", muted: "text-subtle" };

/** Warm (on the repo's kept state) or cold (a fresh copy), with why on hover. */
export function WarmChip({ warm }: { warm: Run["warm"] }) {
  if (!warm) return null;
  const Icon = warm.warm ? Flame : Snowflake;
  return (
    <span title={warm.why} className="inline-flex shrink-0 items-center gap-1 rounded-full border border-line px-1.5 py-px text-[10.5px] text-subtle">
      <Icon className="size-3.5" strokeWidth={1.5} />
      {warm.warm ? "warm" : "cold"}
    </span>
  );
}

/** A fork's run: what it printed is its author's text. */
export function OutsideChip() {
  return (
    <span
      title="This tree came from outside the repository (a fork): what it printed is its author's text."
      className="inline-flex shrink-0 items-center gap-1 rounded-full border border-line-2 px-1.5 py-px text-[10.5px] text-muted"
    >
      <ShieldAlert className="size-3.5" strokeWidth={1.5} /> outside contributor
    </span>
  );
}

// ── cancel and rerun ──

/** Cancel / Rerun for one run, for writers; a refusal says what it means. `onDone` gets the run the API answered. */
export function RunButtons({ run, writer, change, onDone, compact }: { run: Run; writer: boolean; change?: Change; onDone: (r: Run) => void; compact?: boolean }) {
  const [busy, setBusy] = useState<"cancel" | "rerun" | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const can = runActions(run, writer, change && { open: change.state !== "landed" && change.state !== "closed", approved: change.trusted === false ? !!change.run_approved : undefined });
  if (!can.cancel && !can.rerun && !can.needsApproval) return null;
  const act = async (what: "cancel" | "rerun") => {
    setBusy(what);
    setNote(null);
    try {
      onDone(await (what === "cancel" ? codeApi.cancelRun(run.repo, run.number) : codeApi.rerunCheck(run.repo, run.number)));
    } catch (e) {
      setNote(actionRefusal(e, what) ?? (e instanceof Error ? e.message : String(e)));
    } finally {
      setBusy(null);
    }
  };
  const icon = "grid size-6 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-panel-2 hover:text-fg disabled:opacity-40";
  if (compact)
    return (
      <>
        {can.cancel && (
          <button type="button" onClick={() => act("cancel")} disabled={busy !== null} className={icon} aria-label={`Cancel run ${run.number}`} title="Cancel this run">
            <Square className={`size-3.5 ${busy === "cancel" ? "animate-pulse motion-reduce:animate-none" : ""}`} />
          </button>
        )}
        {can.rerun && (
          <button type="button" onClick={() => act("rerun")} disabled={busy !== null} className={icon} aria-label={`Rerun ${run.check}`} title="Run this check again on the change's head">
            <RotateCw className={`size-3.5 ${busy === "rerun" ? "animate-spin motion-reduce:animate-none" : ""}`} />
          </button>
        )}
        {note && (
          <span role="status" className="order-last basis-full pl-6 text-[11.5px] text-danger">
            {note}
          </span>
        )}
      </>
    );
  return (
    <span className="flex flex-wrap items-center gap-2">
      {can.cancel && (
        <button type="button" onClick={() => act("cancel")} disabled={busy !== null} className={btn}>
          <Square className="size-3.5" /> {busy === "cancel" ? <span className="shimmer">Cancelling…</span> : "Cancel"}
        </button>
      )}
      {can.rerun && (
        <button type="button" onClick={() => act("rerun")} disabled={busy !== null} className={btn}>
          <RotateCw className="size-3.5" /> {busy === "rerun" ? <span className="shimmer">Asking…</span> : "Rerun"}
        </button>
      )}
      {can.needsApproval && <span className="text-[11.5px] text-subtle">From a fork: approve its head to run its checks again.</span>}
      {note && (
        <span role="status" className="basis-full text-[11.5px] text-danger">
          {note}
        </span>
      )}
    </span>
  );
}

// ── a change's checks ──

/** What the receipt says, loaded once the page is there: the change's first load carries only its checks. */
const ChangeNotes = onDemand(() => import("./ci-look").then((m) => m.ChangeNotes));

/** Moves when what its preview showed does, which the receipt says too. */
function previewKey(change: Change): string {
  const e = change.preview?.environment;
  return e ? `${e.head ?? ""}:${e.new_errors?.total ?? 0}:${e.slower_routes?.routes.length ?? 0}:${e.replay ? e.replay.differs : ""}` : "";
}

/** The change's runs at its head, by check, refreshed when a check moves and while any is going. */
function useChangeRuns(change: Change) {
  const [runs, setRuns] = useState<Run[] | null>(null);
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const [tick, setTick] = useState(0);
  const key = change.checks.map((c) => `${c.name}:${c.status}:${c.decision?.run ?? ""}`).join(",") + change.head + previewKey(change);
  useEffect(() => {
    let alive = true;
    codeApi.changeRuns(change.id).then(
      (r) => alive && setRuns(r.runs),
      () => alive && setRuns((r) => r ?? []),
    );
    codeApi.changeReceipt(change.id).then(
      (r) => alive && setReceipt(r),
      () => alive && setReceipt(null),
    );
    return () => {
      alive = false;
    };
  }, [change.id, key, tick]);
  const live = (runs?.some(isLive) ?? false) || !!receipt?.second_look.looks.some((l) => l.state === "running");
  useEffect(() => {
    if (!live) return;
    const t = setInterval(() => shown() && setTick((n) => n + 1), 4000);
    return () => clearInterval(t);
  }, [live]);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  useEffect(() => ChangeNotes.warm(), []);
  return { runs, receipt, reload };
}

/** The end of a failed run's log: the part people come for, through the same renderer as the whole log. */
function FailedTail({ run }: { run: Run }) {
  const [text, setText] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.ciLog(run.repo, run.number, { tail: 8192 }).then(
      (p) => {
        if (!alive) return;
        // A tail usually starts mid-line: keep whole lines, the last 16.
        const body = p.offset > 0 ? p.text.slice(p.text.indexOf("\n") + 1) : p.text;
        setText(body.replace(/\n$/, "").split("\n").slice(-16).join("\n"));
      },
      () => alive && setText(run.summary ?? ""),
    );
    return () => {
      alive = false;
    };
  }, [run.repo, run.number, run.summary]);
  return (
    <div className="mt-2 overflow-hidden rounded-lg border border-line bg-bg">
      {text === null ? (
        <div className="space-y-1.5 px-3 py-2.5" aria-label="Reading the log">
          {[70, 52, 64].map((w, i) => (
            <div key={i} className="h-3 rounded bg-panel-2" style={{ width: `${w}%` }} />
          ))}
        </div>
      ) : text ? (
        <LogExcerpt text={text} className="max-h-80 px-3 py-2 text-muted" />
      ) : (
        <p className="px-3 py-2 text-[11.5px] text-subtle">It printed nothing.</p>
      )}
      <Link href={runHref(run.repo, run.number)} className="flex items-center gap-1 border-t border-line px-3 py-1.5 text-[11.5px] text-accent hover:underline">
        The whole log of run #{run.number} <ArrowRight className="size-3.5" />
      </Link>
    </div>
  );
}

const failedKinds = new Set(["failed", "timed_out", "out_of_memory", "couldnt_run", "lost"]);

/**
 * A change's checks: roll CI's own with what was decided and why, how each ended, warm or cold,
 * how long, and its run (a failed one's last lines inline); commit statuses and other reported
 * checks as before. Cancel and Rerun for writers.
 */
export function ChangeChecks({ change, rows, required = [], gated = true, writer, onChanged }: { change: Change; rows: CheckRow[]; required?: string[]; gated?: boolean; writer: boolean; onChanged?: () => void }) {
  const { runs, receipt, reload } = useChangeRuns(change);
  const byName = useMemo(() => {
    const m = new Map<string, Run>();
    for (const r of runs ?? []) if (!m.has(r.check)) m.set(r.check, r);
    return m;
  }, [runs]);
  const byNumber = useMemo(() => new Map((runs ?? []).map((r) => [r.number, r])), [runs]);
  const done = () => {
    reload();
    onChanged?.();
  };
  let tails = 0;
  return (
    <>
      {rows.length > 0 && (
        <ul className="-my-1 divide-y divide-line">
          {rows.map((row) => {
            const check = row.source === "roll" ? change.checks.find((c) => c.name === row.name && c.source === "runner") : undefined;
            const run = check ? ((check.decision?.run !== undefined ? byNumber.get(check.decision.run) : undefined) ?? byName.get(row.name)) : undefined;
            const decision = run ? decisionWords(run.decision) : check?.decision ? decisionWords(check.decision) : null;
            const outcome = run ? outcomeWords(run) : null;
            const ms = run ? runDuration(run) : null;
            const kept = check && receipt?.checks.find((c) => c.name === row.name && c.source === "runner");
            const from = decision?.fromRun ?? run?.number;
            const failed = !!run?.outcome && failedKinds.has(run.outcome.kind);
            const showTail = failed && run!.log.bytes > 0 && tails++ < 3;
            // An outside reporter's link: only ever an http(s) one.
            const link = row.url ? safeHref(row.url) : null;
            return (
              <li key={row.name} className="py-2.5">
                <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1">
                  <CheckIcon status={row.status} />
                  <p className="min-w-0 flex-1 truncate font-mono text-[12px]" title={row.name}>
                    {row.name}
                    {required.includes(row.name) && gated && <span className="ml-1.5 font-sans text-[10px] text-subtle">required</span>}
                  </p>
                  {run?.outside && <OutsideChip />}
                  {run && <WarmChip warm={run.warm} />}
                  {ms !== null && <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{formatMs(ms)}</span>}
                  {run ? (
                    <Link href={runHref(run.repo, run.number)} className="shrink-0 font-mono text-[11px] text-muted hover:text-fg" aria-label={`Open run ${run.number} of ${row.name}`}>
                      #{run.number}
                    </Link>
                  ) : (
                    !check && (
                      <span className="shrink-0 text-right text-[11px] text-subtle">
                        {row.source}
                        {row.creator && <span className="block font-mono text-[10px]">{row.creator}</span>}
                      </span>
                    )
                  )}
                  {link && !run && (
                    <a href={link} target="_blank" rel="noopener noreferrer" className="text-subtle hover:text-fg" aria-label={`Open ${row.name}`}>
                      <ExternalLink className="size-3.5" />
                    </a>
                  )}
                  {run && <RunButtons run={run} writer={writer} change={change} onDone={done} compact />}
                </div>
                <div className="mt-0.5 pl-6">
                  {decision ? (
                    <p className="text-[11.5px] text-muted">
                      <span className="text-fg/80">{decision.label}</span>
                      {outcome && decision.label !== outcome.label && outcome.label !== "not run" && <span className={TONE[outcome.tone]}> · {outcome.label}</span>}
                      {decision.detail && (
                        <span className="block truncate text-subtle" title={decision.detail}>
                          {decision.detail}
                        </span>
                      )}
                    </p>
                  ) : (
                    row.summary && (
                      <p className={`truncate text-[11px] ${row.errored ? "text-danger" : "text-subtle"}`} title={row.summary}>
                        {row.summary}
                      </p>
                    )
                  )}
                  {kept?.files != null && from !== undefined && (
                    <p className="mt-0.5 text-[11.5px] text-subtle">
                      <Link href={runHref(change.repo, from)} className="hover:text-fg">
                        {kept.how === "still_valid" ? "See the files" : `Used ${kept.files.toLocaleString("en-US")} ${kept.files === 1 ? "file" : "files"}`}
                      </Link>
                      {kept.always_runs && `. Runs on every change: ${kept.always_runs}`}
                    </p>
                  )}
                  {showTail && <FailedTail run={run!} />}
                  {failed && !showTail && run!.summary && <LogExcerpt text={run!.summary} className="mt-2 max-h-48 rounded-lg border border-line bg-bg px-3 py-2 text-muted" />}
                  {run && runActions(run, writer, { open: change.state !== "landed" && change.state !== "closed", approved: change.trusted === false ? !!change.run_approved : undefined }).needsApproval && (
                    <p className="mt-1 text-[11.5px] text-subtle">From a fork: a writer approves its head before its checks run again.</p>
                  )}
                </div>
              </li>
            );
          })}
          {runs === null && rows.some((r) => r.source === "roll") && <li className="sr-only">Reading the runs…</li>}
        </ul>
      )}
      {receipt && (
        <Suspense>
          <ChangeNotes receipt={receipt} writer={writer && change.trusted !== false && (change.state === "open" || change.state === "queued")} onChanged={reload} />
        </Suspense>
      )}
    </>
  );
}
