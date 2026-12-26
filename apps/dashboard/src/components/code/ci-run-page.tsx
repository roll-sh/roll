import { ArrowRight, ShieldAlert } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { shown } from "@/lib/shown";
import { Link } from "@/components/link";
import { changeHref, changesetHref, runHref } from "@/components/repo/paths";
import { codeApi, type Run } from "@/lib/code-api";
import { followLog, type FollowState } from "@/lib/ci-follow";
import { LogText } from "@/lib/ci-log";
import { decisionWords, formatMs, formatNanos, isLive, noRates, outcomeWords, runFor, STAGE_LABEL } from "@/lib/ci-runs";
import { runnersHref } from "@/lib/ci-runners";
import { shortId } from "@/lib/code-names";
import { streamSse } from "@/lib/sse";
import { ago, formatDateTime } from "@/lib/time";
import { useMarkActions } from "../mark-state";
import { LogExcerpt, LogView } from "./ci-log-view";
import { CheckIcon } from "./shared";
import { RunFilesCard } from "./ci-receipt";
import { OutsideChip, RunButtons, TONE, WarmChip } from "./ci-runs";

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-[7.5rem_minmax(0,1fr)] gap-3 py-1.5">
      <dt className="text-subtle">{label}</dt>
      <dd className="min-w-0 break-words">{children}</dd>
    </div>
  );
}

const ms = (n: number | null | undefined) => <span className="font-mono tabular-nums">{formatMs(n)}</span>;

/** How long since `since` (Unix seconds), ticking: a going run's time so far. It starts from the
 * page's `now` (seconds), so the server and the browser render the same first frame. */
function Elapsed({ since, from }: { since: number; from: number }) {
  const [now, setNow] = useState(() => from * 1000);
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, []);
  return (
    <span className="font-mono text-accent tabular-nums">
      {formatMs(Math.max(0, now - since * 1000))} <span className="font-sans text-muted">so far</span>
    </span>
  );
}

/** Following the log: a `LogText` that grows as `followLog` hands it text, re-rendered at most once a frame. */
function useRunLog(repo: string, number: number, enabled: boolean) {
  const [log] = useState(() => new LogText());
  const [version, setVersion] = useState(0);
  const [state, setState] = useState<FollowState | null>(null);
  // Where the text so far ends, in bytes: following again (a remount in development) starts there.
  const next = useRef(0);
  useEffect(() => {
    if (!enabled) return;
    let frame = 0;
    const bump = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        setVersion((v) => v + 1);
      });
    };
    const stop = followLog({
      url: (o) => codeApi.ciLogStreamUrl(repo, number, o),
      from: next.current,
      connect: (url, h) => streamSse(url, { headers: codeApi.authHeaders, ...h }),
      onText: (t) => {
        log.append(t);
        bump();
      },
      onState: (st) => {
        next.current = st.next;
        setState(st);
      },
    });
    return () => {
      stop();
      cancelAnimationFrame(frame);
    };
  }, [repo, number, enabled, log]);
  return { log, version, state };
}

function LogStatus({ state, run }: { state: FollowState | null; run: Run }) {
  if (!state || state.phase === "connecting") return <span className="shimmer">{state?.next ? "Reconnecting…" : "Reading the log…"}</span>;
  if (state.phase === "waiting")
    return (
      <span className="text-muted">
        Waiting for the run to start{state.said ? ` (${state.said})` : ""}: following again.
      </span>
    );
  if (state.phase === "live")
    return (
      <span className="flex items-center gap-1.5 text-muted">
        {isLive(run) && <span className="size-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" aria-hidden />}
        {isLive(run) ? "Following the log live" : "Reading the log…"}
        {state.error && <span className="text-danger">· {state.error}; trying again</span>}
      </span>
    );
  const end = state.end!;
  return (
    <span className="flex flex-wrap items-center gap-x-3 gap-y-1">
      <span>The log ended.</span>
      {end.incomplete && <span className="text-danger">It stops short of what the job printed{run.log.short_why ? `: ${run.log.short_why}` : ""}.</span>}
      {end.cut && <span className="text-muted">It was cut at its 16 MiB cap; the job went on, and the end of its output is in the run&apos;s summary below.</span>}
    </span>
  );
}

/** The run's own log section: followed while it goes, or read whole once it ended. */
function RunLog({ run }: { run: Run }) {
  const notRun = run.outcome?.kind === "not_run";
  const { log, version, state } = useRunLog(run.repo, run.number, !notRun);
  if (notRun)
    return (
      <div className="rounded-xl border border-line bg-panel px-5 py-10 text-center text-[13px] text-subtle">
        This check didn&apos;t run, so there&apos;s no log: {decisionWords(run.decision).detail || decisionWords(run.decision).label}.
      </div>
    );
  const cut = state?.end?.cut ?? run.log.cut;
  return (
    <div className="space-y-3">
      <LogView
        log={log}
        version={version}
        cut={cut}
        live={isLive(run) && state?.phase !== "ended"}
        failed={run.status === "failure"}
        name={`${run.repo.replace("/", "-")}-run-${run.number}.log`}
        status={<LogStatus state={state} run={run} />}
      />
      {cut && run.summary && (
        <section className="rounded-xl border border-line bg-panel">
          <h3 className="border-b border-line px-4 py-2 text-[12px] font-medium">The end of its output (the run&apos;s summary)</h3>
          <LogExcerpt text={run.summary} className="max-h-72 px-4 py-2 text-muted" />
        </section>
      )}
    </div>
  );
}

/** Drives the shared marks: thinking while the run being watched goes, then success or error once. */
function useRunMarks(run: Run) {
  const marks = useMarkActions();
  const watched = useRef(false);
  const live = isLive(run);
  useEffect(() => {
    if (live) {
      watched.current = true;
      marks.setState("thinking");
    } else if (watched.current) {
      watched.current = false;
      if (run.status === "success") marks.play([["success", 2000]]);
      else if (run.status === "failure") marks.play([["error", 1600]]);
      else marks.setState("idle");
    }
  }, [live, run.status, marks]);
  useEffect(
    () => () => {
      if (watched.current) marks.setState("idle");
    },
    [marks],
  );
}

/**
 * One run: what it was for, the decision and why, how it ran and ended, what it cost, and its whole
 * log, followed live while it goes. Everyone who can read the repo reads it; writers cancel or rerun.
 */
export function RunPage({ initial, writer, now, onRerun }: { initial: Run; writer: boolean; now: number; onRerun: (r: Run) => void }) {
  const [run, setRun] = useState(initial);
  useEffect(() => setRun(initial), [initial]);
  const live = isLive(run);
  useRunMarks(run);
  // The record moves while the run goes (timings, then outcome and cost).
  useEffect(() => {
    if (!live) return;
    let alive = true;
    const t = setInterval(() => {
      if (!shown()) return;
      codeApi.ciRun(run.repo, run.number).then(
        (r) => alive && setRun(r),
        () => {},
      );
    }, 3000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [live, run.repo, run.number]);

  const d = decisionWords(run.decision);
  const o = outcomeWords(run);
  const c = run.cost;
  const t = run.timings;
  return (
    <div className="space-y-6">
      <header className="flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <p className="text-[12px] text-subtle">
            <Link href={`/${run.repo}/ci`} className="hover:text-fg">
              CI
            </Link>{" "}
            / run <span className="font-mono">#{run.number}</span>
          </p>
          <h1 className="mt-1 flex min-w-0 items-center gap-2.5 text-[24px] leading-tight font-semibold tracking-[-0.04em]">
            <CheckIcon status={run.status} />
            <span className="truncate font-mono text-[20px] tracking-[-0.02em]" title={run.check}>
              {run.check}
            </span>
          </h1>
          <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-[13px] text-muted">
            <span className={TONE[o.tone]}>{o.label}</span>
            <span aria-hidden>·</span>
            <span>{d.label}</span>
            <span aria-hidden>·</span>
            {run.change?.number ? (
              <Link href={changeHref(run.repo, run.change.number)} className="text-fg hover:text-accent">
                {runFor(run)}
              </Link>
            ) : (
              <span>{runFor(run)}</span>
            )}
            <span aria-hidden>·</span>
            <span title={formatDateTime(run.created_at)}>{ago(run.created_at, now)}</span>
            {run.outside && <OutsideChip />}
            <WarmChip warm={run.warm} />
          </div>
        </div>
        <RunButtons run={run} writer={writer} onDone={(r) => (r.number === run.number ? setRun(r) : onRerun(r))} />
      </header>

      {run.outside && (
        <p className="flex items-start gap-2 rounded-lg border border-line bg-panel px-4 py-3 text-[12.5px] text-muted">
          <ShieldAlert className="mt-0.5 size-4 shrink-0" strokeWidth={1.5} />
          This run is of code from outside the repository (a fork&apos;s change). Its log is masked like any run&apos;s, and everything in
          it is that contributor&apos;s text: shown as text only, links never followed for you.
        </p>
      )}

      <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_20rem]">
        <div className="min-w-0">
          <RunLog key={`${run.repo}#${run.number}`} run={run} />
        </div>
        <aside className="min-w-0 space-y-4 text-[12.5px]">
          <section className="rounded-xl border border-line bg-panel px-4 py-3">
            <h2 className="mb-1 text-[13px] font-medium">Decision</h2>
            <p>{d.label}</p>
            {d.detail && <p className="mt-1 text-muted">{d.detail}</p>}
            {d.fromRun !== null && (
              <Link href={runHref(run.repo, d.fromRun)} className="mt-1 inline-flex items-center gap-1 text-accent hover:underline">
                Run #{d.fromRun} <ArrowRight className="size-3.5" />
              </Link>
            )}
          </section>
          <RunFilesCard run={run} />
          <dl className="divide-y divide-line rounded-xl border border-line bg-panel px-4 py-1.5">
            <Fact label="Stage">{STAGE_LABEL[run.stage]}</Fact>
            <Fact label="Changeset">
              <Link href={changesetHref(run.repo, run.changeset)} className="font-mono hover:text-accent">
                {shortId(run.changeset)}
              </Link>
            </Fact>
            {run.tree && (
              <Fact label="Tree">
                <span className="font-mono" title={run.tree}>
                  {run.tree.slice(0, 12)}
                </span>
              </Fact>
            )}
            <Fact label="Runner">
              {run.runner.class === "self" ? (
                <Link href={runnersHref(run.repo.split("/")[0])} className="font-mono hover:text-accent" title={`${run.runner.name}: one of the owner's own machines`}>
                  {run.runner.name}
                </Link>
              ) : (
                "roll's own"
              )}
            </Fact>
            <Fact label="Code">{run.trusted ? "the repo's own" : <span className="text-fg">an outside contributor&apos;s (a fork)</span>}</Fact>
            {run.warm && <Fact label={run.warm.warm ? "Warm" : "Cold"}>{run.warm.why}</Fact>}
            {run.size && (
              <Fact label="Size">
                <span className="font-mono">
                  {run.size.cpus} vCPU · {run.size.memory_mb.toLocaleString("en-US")} MiB
                </span>
              </Fact>
            )}
            {/* Where it ran and what it cost roll are the owner's, not every reader's (a public repo's visitors too). */}
            {writer && run.node && (
              <Fact label="Node">
                <span className="font-mono">{run.node}</span>
              </Fact>
            )}
            <Fact label="Queued">{t ? ms(t.queued_ms) : live ? <span className="text-muted">{run.waits_for ?? "waiting to start"}</span> : "—"}</Fact>
            <Fact label="Preparing">{ms(t?.preparing_ms)}</Fact>
            <Fact label="Running">{t?.running_ms != null || !live || !run.started_at ? ms(t?.running_ms) : <Elapsed since={run.started_at} from={now} />}</Fact>
            <Fact label="First output">{ms(t?.first_output_ms)}</Fact>
            <Fact label="Log">
              <span className="font-mono tabular-nums">{(run.log.bytes / 1024).toLocaleString("en-US", { maximumFractionDigits: 1 })} KiB</span>
              {run.log.cut && <span className="text-muted"> · cut at its cap</span>}
              {run.log.incomplete && <span className="text-danger" title={run.log.short_why ?? undefined}> · incomplete</span>}
            </Fact>
          </dl>
          <section className="rounded-xl border border-line bg-panel px-4 py-3">
            <h2 className="mb-2 text-[13px] font-medium">Cost</h2>
            {!c ? (
              <p className="text-muted">Counted when it ends.</p>
            ) : c.charged_to === "owner" ? (
              <div className="space-y-1">
                <p>
                  <span className="font-mono font-medium tabular-nums">{formatNanos(c.price_nanos)}</span> <span className="text-muted">for {formatMs(c.billed_ms)}</span>
                </p>
                {writer && <p className="text-[11.5px] text-subtle">Its preparing and running time at its size, never the wait for room. The plan&apos;s free minutes come first.</p>}
              </div>
            ) : (
              <div className="space-y-1">
                <p>
                  <span className="font-mono">$0</span> to the owner
                </p>
                {c.free && writer && <p className="text-muted">{noRates(run) ? "This server's runner has no rates set (ROLL_CODE_RUNNER_RATES), so its runs cost nothing: roll doesn't guess what the operator's hardware costs." : c.free}</p>}
              </div>
            )}
          </section>
        </aside>
      </div>
    </div>
  );
}
