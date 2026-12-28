import { ArrowLeft, ArrowRight, X } from "lucide-react";
import { useEffect, useMemo, useState, type FormEvent } from "react";
import { shown } from "@/lib/shown";
import { Link } from "@/components/link";
import { useNavigate } from "@tanstack/react-router";
import { codeApi, type CiUsage, type CiView, type Green, type Run, type RunList, type UsageAmounts } from "@/lib/code-api";
import { decisionWords, formatMs, formatNanos, isLive, outcomeWords, runDuration, runFor, STAGE_LABEL, STAGES, STATUS_LABEL, STATUSES, type Tone } from "@/lib/ci-runs";
import { monthKey, monthLabel, recentMonths } from "@/lib/ai-review";
import { ago, formatDateTime } from "@/lib/time";
import { Select } from "../agents/ui/select";
import { Connecting, input, Panel } from "../ui";
import { listHead, listRow } from "@/components/repo/list-look";
import { runHref } from "@/components/repo/paths";
import { CiEstimate } from "./ci-estimate";
import { CiHealth } from "./ci-health";
import { MoveActions, offersMove, useRepoActions } from "./ci-move";
import { More } from "./ci-receipt";
import { OutsideChip, WarmChip } from "./ci-runs";
import { CheckStrips } from "./ci-strips";
import { StarterChecks } from "./ci-starter";
import { CheckIcon } from "./shared";

const TONE: Record<Tone, string> = { ok: "text-ok", danger: "text-danger", busy: "text-accent", muted: "text-subtle" };
/** No filter: a check can be called anything but this. */
const ANY = " ";
const DOCS = "https://github.com/roll-sh/roll/blob/main/docs/code/README.md#rolltoml";

export interface RunsFilter {
  check?: string;
  status?: string;
  stage?: string;
  change?: string;
  before?: number;
}

/** `?check=…&status=…` for a filter (the page's own URL; empty keys left out). */
function filterHref(f: RunsFilter): string {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(f)) if (v !== undefined && v !== "") q.set(k, String(v));
  const s = q.toString();
  return s ? `?${s}` : "?";
}

function Row({ run, now }: { run: Run; now: number }) {
  const o = outcomeWords(run);
  const d = decisionWords(run.decision);
  const took = runDuration(run);
  const price = run.cost?.charged_to === "owner" ? formatNanos(run.cost.price_nanos) : run.cost ? "free" : null;
  return (
    <li>
      <Link href={runHref(run.repo, run.number)} className={`${listRow} text-[12.5px] text-muted`}>
        <CheckIcon status={run.status} />
        <span className="min-w-0 shrink-0 truncate text-[13.5px] font-medium text-fg max-sm:max-w-32" title={`${run.check} #${run.number}`}>
          {run.check}
        </span>
        <span className="min-w-0 flex-1 truncate">
          {/* The mark says it passed, and that it ran goes without saying. */}
          {o.label !== "passed" && <span className={TONE[o.tone]}>{o.label}, </span>}
          {d.label !== "ran" && `${d.label}, `}
          {runFor(run)}
        </span>
        {run.outside && <OutsideChip />}
        <span className="max-sm:hidden">
          <WarmChip warm={run.warm} />
        </span>
        {price && <span className="shrink-0 text-subtle tabular-nums max-sm:hidden">{price}</span>}
        <span className="w-16 shrink-0 text-right tabular-nums max-sm:hidden">{isLive(run) ? "" : took !== null ? formatMs(took) : ""}</span>
        <span className="w-16 shrink-0 text-right text-subtle" title={formatDateTime(run.created_at)}>
          {ago(run.created_at, now)}
        </span>
      </Link>
    </li>
  );
}

/**
 * A repo's CI runs, newest first: filtered by check, status, stage and change through the page's
 * URL, paged as the API pages (`before`). Live while anything on the page is going.
 */
export function RunsTab({ repo, list, checks, counters = null, green = null, filter, now }: { repo: string; list: RunList | null; checks: string[]; counters?: CiView["counters"] | null; green?: Green | null; filter: RunsFilter; now: number }) {
  const navigate = useNavigate();
  const [runs, setRuns] = useState(list);
  useEffect(() => setRuns(list), [list]);
  const live = runs?.runs.some(isLive) ?? false;
  // Going runs move: the page refreshes its rows while one is on it (the first page only).
  useEffect(() => {
    if (!live || filter.before) return;
    let alive = true;
    const t = setInterval(() => {
      if (!shown()) return;
      codeApi
        .ciRuns(repo, { check: filter.check, status: filter.status as Run["status"], stage: filter.stage as Run["stage"], change: filter.change, limit: 50 })
        .then((r) => alive && setRuns(r), () => {});
    }, 4000);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [live, repo, filter.before, filter.check, filter.status, filter.stage, filter.change]);

  const [change, setChange] = useState(filter.change ?? "");
  useEffect(() => setChange(filter.change ?? ""), [filter.change]);
  const go = (patch: Partial<RunsFilter>) => navigate({ href: filterHref({ ...filter, before: undefined, ...patch }) });
  const filtered = !!(filter.check || filter.status || filter.stage || filter.change);
  const knownChecks = useMemo(() => [...new Set([...checks, ...(filter.check ? [filter.check] : [])])].sort(), [checks, filter.check]);

  return (
    <div className="space-y-6">
      {!filtered && !filter.before && <CiHealth repo={repo} green={green} counters={counters} />}
      {!filtered && !filter.before && !!runs?.runs.length && <CheckStrips repo={repo} runs={runs.runs} now={now} pick={(check) => go({ check })} />}
      {!filtered && !filter.before && !!list?.runs.length && <CiEstimate repo={repo} newest={list.runs[0]!.number} />}
      <section aria-label="Runs">
      <form
        className={`${listHead} flex-wrap gap-y-1 py-1`}
        aria-label="Filter runs"
        onSubmit={(e: FormEvent) => {
          e.preventDefault();
          go({ change: change.trim().replace(/^#/, "") || undefined });
        }}
      >
        <h2 className="mr-1 text-[13px] font-medium">Runs</h2>
        <Select label="Check" variant="ghost" value={filter.check ?? ANY} onChange={(v) => go({ check: v === ANY ? undefined : v })} options={[{ value: ANY, label: "Every check" }, ...knownChecks.map((c) => ({ value: c, label: c }))]} />
        <Select label="Result" variant="ghost" value={filter.status ?? ANY} onChange={(v) => go({ status: v === ANY ? undefined : v })} options={[{ value: ANY, label: "Any result" }, ...STATUSES.map((s) => ({ value: s as string, label: STATUS_LABEL[s] }))]} />
        <Select label="When it ran" variant="ghost" value={filter.stage ?? ANY} onChange={(v) => go({ stage: v === ANY ? undefined : v })} options={[{ value: ANY, label: "Any time" }, ...STAGES.map((s) => ({ value: s as string, label: STAGE_LABEL[s] }))]} />
        <input value={change} onChange={(e) => setChange(e.target.value)} placeholder="Pull request #" aria-label="Pull request number" inputMode="numeric" className="h-7 w-32 rounded-md bg-transparent px-1.5 text-[12.5px] outline-none placeholder:text-muted hover:bg-fg/[0.06] focus:bg-fg/[0.06]" />
        {filtered && (
          <Link href="?" className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[12px] text-muted hover:text-fg">
            <X className="size-3.5" /> Clear
          </Link>
        )}
        {live && (
          <span className="ml-auto flex items-center gap-1.5 text-[12px] text-muted">
            <span className="size-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" aria-hidden /> runs going
          </span>
        )}
      </form>

      {!runs ? (
        <p className="px-5 py-12 text-center text-[13px] text-muted">
          {filter.change ? `No pull request #${filter.change} in this repository.` : "Runs aren't available here."}
        </p>
      ) : runs.runs.length === 0 ? (
        filtered || filter.before ? (
          <p className="px-5 py-12 text-center text-[13px] text-muted">No runs match.</p>
        ) : (
          <NoRuns repo={repo} hasChecks={checks.length > 0} />
        )
      ) : (
        <ul className="py-1">
          {runs.runs.map((r) => (
            <Row key={r.number} run={r} now={now} />
          ))}
        </ul>
      )}
      </section>

      {(filter.before || runs?.next_before) && (
        <nav className="flex items-center justify-between text-[12.5px]" aria-label="Pages">
          {filter.before ? (
            <Link href={filterHref({ ...filter, before: undefined })} className="inline-flex items-center gap-1 text-muted hover:text-fg">
              <ArrowLeft className="size-3.5" /> Newest
            </Link>
          ) : (
            <span />
          )}
          {runs?.next_before && (
            <Link href={filterHref({ ...filter, before: runs.next_before })} className="inline-flex items-center gap-1 text-muted hover:text-fg">
              Older <ArrowRight className="size-3.5" />
            </Link>
          )}
        </nav>
      )}
    </div>
  );
}

/**
 * No runs yet: the repo's GitHub Actions jobs, ready to run here, or the checks its own files
 * suggest. Either is one button that opens a pull request.
 */
function NoRuns({ repo, hasChecks }: { repo: string; hasChecks: boolean }) {
  const [actions, setActions] = useRepoActions(repo, !hasChecks);
  if (actions === undefined)
    return (
      <div className="px-3 py-6">
        <Connecting shape="lines" rows={4} label="Reading how this repository is tested…" />
      </div>
    );
  if (actions && offersMove(actions))
    return (
      <div className="space-y-8 px-3 py-6">
        <MoveActions repo={repo} state={actions} onChange={setActions} />
        <More label="Or let roll run only the tests a change could have broken">
          <OwnChecks repo={repo} hasChecks={false} />
        </More>
      </div>
    );
  return (
    <div className="px-3 py-6">
      <h2 className="text-[15px] font-medium">{hasChecks ? "No runs yet" : "No checks yet"}</h2>
      {actions?.needs === "organisation" && actions.moves.length > 0 && <p className="mt-2 max-w-2xl text-[13px] text-muted">Your GitHub Actions stay at GitHub: {actions.needs_because}. Checks in roll work for any account.</p>}
      <OwnChecks repo={repo} hasChecks={hasChecks} />
    </div>
  );
}

/** roll's own checks: what they do, and the ones the repo's files suggest. */
function OwnChecks({ repo, hasChecks }: { repo: string; hasChecks: boolean }) {
  return (
    <div>
      <p className="mt-2 max-w-2xl text-[13px] text-muted">
        {hasChecks
          ? "Checks run on every pull request, again in the queue before it lands, and once more after. Their results show here."
          : "When code changes, roll runs only the tests that change could have broken, and shows what it checked and what it didn't. Say what your tests are once, in roll.toml, and roll works out the rest."}
      </p>
      {!hasChecks && <StarterChecks repo={repo} />}
      <a href={DOCS} target="_blank" rel="noopener noreferrer" className="mt-4 inline-flex min-h-6 items-center gap-1 text-[13px] text-accent hover:underline">
        roll.toml&apos;s checks: paths, needs, secrets, sizes <ArrowRight className="size-3.5" />
      </a>
    </div>
  );
}

// ── usage ──

function Amounts({ a, strong }: { a: UsageAmounts; strong?: boolean }) {
  return (
    <>
      <td className="py-1.5 pr-3 text-right font-mono tabular-nums">{a.runs.toLocaleString("en-US")}</td>
      <td className="hidden py-1.5 pr-3 text-right font-mono text-subtle tabular-nums sm:table-cell">{(a.not_run + a.free_runs).toLocaleString("en-US")}</td>
      <td className="py-1.5 pr-3 text-right font-mono tabular-nums">{formatMs(a.billed_ms)}</td>
      <td className={`py-1.5 text-right font-mono tabular-nums ${strong ? "font-medium" : ""}`}>{formatNanos(a.price_nanos)}</td>
    </>
  );
}

/** How much of the plan's free minutes this month has used, and what happens after them. */
function FreeMinutes({ plan }: { plan: NonNullable<CiUsage["plan"]> }) {
  if (plan.free_minutes === 0) return null;
  const used = Math.min(plan.used_minutes, plan.free_minutes);
  const whole = (n: number) => Math.round(n).toLocaleString("en-US");
  return (
    <div className="max-w-md">
      <div className="mb-1.5 flex items-baseline justify-between gap-3">
        <span>Free minutes this month</span>
        <span className="font-mono text-muted tabular-nums">
          {whole(used)} of {whole(plan.free_minutes)}
        </span>
      </div>
      <div className="h-1.5 overflow-hidden rounded-full bg-line" role="meter" aria-label="Free minutes used" aria-valuemin={0} aria-valuemax={plan.free_minutes} aria-valuenow={Math.round(used)}>
        <div className="h-full rounded-full bg-accent" style={{ width: `${(used / plan.free_minutes) * 100}%` }} />
      </div>
      <p className="mt-1.5 text-[11.5px] text-subtle">
        Minutes of a 2 CPU check; a larger one uses them faster. {plan.stops ? "After them, checks wait for next month or a larger plan." : "After them, you pay by the minute."}
      </p>
    </div>
  );
}

/**
 * What an owner's CI runs cost in a month, beside the reviewer's spend on the owner's billing: per
 * repo (and per check), the time and its price, and how much of the plan's free minutes this
 * month has used. Says plainly when runs cost nothing because the runner has no rates. With
 * `repo`, that repo's alone (its settings, for its managers), its checks open.
 */
export function CiUsagePanel({ owner, repo }: { owner: string; repo?: string }) {
  const months = useMemo(() => recentMonths(new Date(), 12), []);
  const [month, setMonth] = useState(() => monthKey(new Date()));
  const [usage, setUsage] = useState<CiUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(repo ?? null);

  useEffect(() => {
    let alive = true;
    setUsage(null);
    (repo ? codeApi.repoCiUsage(repo, month) : codeApi.ownerCiUsage(owner, month)).then(
      (u) => {
        if (!alive) return;
        setUsage(u);
        setError(null);
      },
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [owner, repo, month]);

  return (
    <section id="ci-usage" className="scroll-mt-24">
      <Panel
        title="CI run time"
        aside={
          <select value={month} onChange={(e) => setMonth(e.target.value)} className={`${input} py-1 text-[12px]`} aria-label="Month">
            {months.map((m) => (
              <option key={m} value={m}>
                {monthLabel(m)}
              </option>
            ))}
          </select>
        }
      >
        <div className="space-y-4 px-5 py-4 text-[12.5px]">
          {!usage ? (
            error ? (
              <p className="text-danger">{error}</p>
            ) : (
              <Connecting shape="lines" rows={2} label="Loading CI usage…" />
            )
          ) : (
            <>
              <p className="max-w-3xl text-muted">
                A check costs what it ran, by the millisecond: $0.0012 a minute for 2 CPUs and 8 GB. Waiting is free, and so is every check roll didn&apos;t have to run.
              </p>
              {usage.plan && month === months[0] && <FreeMinutes plan={usage.plan} />}
              {usage.totals.free.no_rates > 0 && (
                <p className="rounded-lg border border-line bg-bg px-3 py-2 text-muted">
                  This server&apos;s runner has <span className="text-fg">no rates set</span> (<span className="font-mono">ROLL_CODE_RUNNER_RATES</span>), so its runs cost
                  nothing: roll doesn&apos;t guess what the operator&apos;s hardware costs. Each run&apos;s page says why it was free.
                </p>
              )}
              {usage.repos.length === 0 ? (
                <p className="text-subtle">No CI runs in {monthLabel(usage.month)}.</p>
              ) : (
                <div className="scroll-fade-x overflow-x-auto">
                  <table className="w-full text-[12px]">
                    <thead className="text-left text-[11px] text-subtle">
                      <tr className="border-b border-line">
                        <th className="py-1.5 pr-3 font-normal">Repository</th>
                        <th className="py-1.5 pr-3 text-right font-normal">Runs</th>
                        <th className="hidden py-1.5 pr-3 text-right font-normal sm:table-cell">Free</th>
                        <th className="py-1.5 pr-3 text-right font-normal">Billed</th>
                        <th className="py-1.5 text-right font-normal">Price</th>
                      </tr>
                    </thead>
                    <tbody>
                      {usage.repos.map((r) => (
                        <RepoRows key={r.repo} repo={r} open={open === r.repo} onToggle={() => setOpen((o) => (o === r.repo ? null : r.repo))} />
                      ))}
                      <tr className="border-t border-line-2">
                        <td className="py-1.5 pr-3 font-medium">Total</td>
                        <Amounts a={usage.totals} strong />
                      </tr>
                    </tbody>
                  </table>
                </div>
              )}
            </>
          )}
        </div>
      </Panel>
    </section>
  );
}

function RepoRows({ repo: r, open, onToggle }: { repo: CiUsage["repos"][number]; open: boolean; onToggle: () => void }) {
  return (
    <>
      <tr className="border-b border-line">
        <td className="py-1.5 pr-3">
          <button type="button" onClick={onToggle} aria-expanded={open} className="flex min-w-0 items-center gap-1.5 text-left font-mono hover:text-fg">
            <span className="text-subtle">{open ? "−" : "+"}</span>
            <span className="truncate" title={r.repo}>
              {r.repo}
            </span>
          </button>
        </td>
        <Amounts a={r} />
      </tr>
      {open &&
        r.checks.map((c) => (
          <tr key={c.check} className="border-b border-line text-muted">
            <td className="py-1 pr-3 pl-5">
              <Link href={`/${r.repo}/ci?check=${encodeURIComponent(c.check)}`} className="font-mono hover:text-fg" title={c.check}>
                {c.check}
              </Link>
            </td>
            <Amounts a={c} />
          </tr>
        ))}
    </>
  );
}
