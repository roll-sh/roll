import { ArrowLeft, ArrowRight, X } from "lucide-react";
import { useEffect, useMemo, useState, type FormEvent } from "react";
import { Link } from "@/components/link";
import { useNavigate } from "@tanstack/react-router";
import { codeApi, type CiUsage, type Run, type RunList, type UsageAmounts } from "@/lib/code-api";
import { decisionWords, formatMs, formatNanos, isLive, noRates, outcomeWords, runDuration, runFor, STAGE_LABEL, STAGES, STATUSES, type Tone } from "@/lib/ci-runs";
import { monthKey, monthLabel, recentMonths } from "@/lib/ai-review";
import { ago, formatDateTime } from "@/lib/time";
import { Connecting, input, Panel } from "../ui";
import { runHref } from "@/components/repo/paths";
import { OutsideChip, WarmChip } from "./ci-runs";
import { CheckIcon } from "./shared";

const TONE: Record<Tone, string> = { ok: "text-ok", danger: "text-danger", busy: "text-accent", muted: "text-subtle" };
const DOCS = "https://github.com/roll-sh/roll/blob/main/docs/code/README.md#rolltoml";
const EXAMPLE = `[checks.test]
image = "node:22"
run = "npm ci && npm test"`;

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
    <li className="border-b border-line last:border-0">
      <Link href={runHref(run.repo, run.number)} className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-3 gap-y-0.5 px-4 py-2.5 transition-colors hover:bg-fg/[0.03] sm:grid-cols-[auto_minmax(0,1fr)_7rem_5.5rem_5rem]">
        <CheckIcon status={run.status} />
        <span className="min-w-0">
          <span className="flex min-w-0 items-center gap-2">
            <span className="truncate font-mono text-[12.5px]" title={run.check}>
              {run.check}
            </span>
            <span className="shrink-0 font-mono text-[11px] text-subtle">#{run.number}</span>
            {run.outside && <OutsideChip />}
          </span>
          <span className="block truncate text-[11.5px] text-muted">
            <span className={TONE[o.tone]}>{o.label}</span> · {d.label} · {runFor(run)}
          </span>
        </span>
        <span className="hidden justify-self-start sm:block">
          <WarmChip warm={run.warm} />
        </span>
        <span className="hidden text-right font-mono text-[11.5px] text-subtle tabular-nums sm:block">
          {took !== null ? formatMs(took) : isLive(run) ? <span className="text-accent">…</span> : "—"}
          {price && <span className="block text-[10.5px]">{price}</span>}
        </span>
        <span className="text-right text-[11.5px] text-subtle" title={formatDateTime(run.created_at)}>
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
export function RunsTab({ repo, list, checks, filter, now }: { repo: string; list: RunList | null; checks: string[]; filter: RunsFilter; now: number }) {
  const navigate = useNavigate();
  const [runs, setRuns] = useState(list);
  useEffect(() => setRuns(list), [list]);
  const live = runs?.runs.some(isLive) ?? false;
  // Going runs move: the page refreshes its rows while one is on it (the first page only).
  useEffect(() => {
    if (!live || filter.before) return;
    let alive = true;
    const t = setInterval(() => {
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
  const sel = `${input} py-1 text-[12px]`;
  const knownChecks = useMemo(() => [...new Set([...checks, ...(filter.check ? [filter.check] : [])])].sort(), [checks, filter.check]);

  return (
    <div className="space-y-4">
      <form
        className="flex flex-wrap items-center gap-2"
        aria-label="Filter runs"
        onSubmit={(e: FormEvent) => {
          e.preventDefault();
          go({ change: change.trim().replace(/^#/, "") || undefined });
        }}
      >
        <select value={filter.check ?? ""} onChange={(e) => go({ check: e.target.value || undefined })} className={sel} aria-label="Check">
          <option value="">Every check</option>
          {knownChecks.map((c) => (
            <option key={c} value={c}>
              {c}
            </option>
          ))}
        </select>
        <select value={filter.status ?? ""} onChange={(e) => go({ status: e.target.value || undefined })} className={sel} aria-label="Status">
          <option value="">Any status</option>
          {STATUSES.map((s) => (
            <option key={s} value={s}>
              {s}
            </option>
          ))}
        </select>
        <select value={filter.stage ?? ""} onChange={(e) => go({ stage: e.target.value || undefined })} className={sel} aria-label="Stage">
          <option value="">Every stage</option>
          {STAGES.map((s) => (
            <option key={s} value={s}>
              {STAGE_LABEL[s]}
            </option>
          ))}
        </select>
        <input value={change} onChange={(e) => setChange(e.target.value)} placeholder="Change #" aria-label="Change number" inputMode="numeric" className={`${sel} w-24 font-mono`} />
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
        <p className="rounded-xl border border-line bg-panel px-5 py-12 text-center text-[13px] text-subtle">
          {filter.change ? `No change #${filter.change} in this repository.` : "Runs aren't available here."}
        </p>
      ) : runs.runs.length === 0 ? (
        filtered || filter.before ? (
          <p className="rounded-xl border border-line bg-panel px-5 py-12 text-center text-[13px] text-subtle">No runs match.</p>
        ) : (
          <NoRuns hasChecks={checks.length > 0} />
        )
      ) : (
        <ul className="overflow-hidden rounded-xl border border-line bg-panel">
          {runs.runs.map((r) => (
            <Row key={r.number} run={r} now={now} />
          ))}
        </ul>
      )}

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

/** No runs yet: how to add a check, in three lines of roll.toml. */
function NoRuns({ hasChecks }: { hasChecks: boolean }) {
  return (
    <div className="rounded-xl border border-line bg-panel px-6 py-8">
      <h2 className="text-[15px] font-medium">{hasChecks ? "No runs yet" : "No checks yet"}</h2>
      <p className="mt-2 max-w-2xl text-[13px] text-muted">
        {hasChecks
          ? "Checks run on every change pushed to this repository, in the merge queue and on the default branch after a landing. They'll show here as they're decided and run."
          : "roll CI runs the checks a repository declares in roll.toml at its root: each in a container of its own, on every change, in the merge queue and after a landing. Add one like this:"}
      </p>
      {!hasChecks && <pre className="mt-4 max-w-xl overflow-x-auto rounded-lg border border-line bg-bg px-4 py-3 font-mono text-[12px] leading-5">{EXAMPLE}</pre>}
      <a href={DOCS} target="_blank" rel="noopener noreferrer" className="mt-4 inline-flex items-center gap-1 text-[13px] text-accent hover:underline">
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
      <td className="hidden py-1.5 pr-3 text-right font-mono text-muted tabular-nums md:table-cell">{formatNanos(a.cost_nanos)}</td>
      <td className="hidden py-1.5 pr-3 text-right font-mono text-muted tabular-nums md:table-cell">{formatNanos(a.markup_nanos)}</td>
      <td className={`py-1.5 text-right font-mono tabular-nums ${strong ? "font-medium" : ""}`}>{formatNanos(a.price_nanos)}</td>
    </>
  );
}

/**
 * What an owner's CI runs cost in a month, beside the reviewer's spend on the owner's billing: per
 * repo (and per check), the provider's cost, roll's markup and the total, the same breakdown
 * sandboxes show. Says plainly when runs cost nothing because the runner has no rates.
 */
export function CiUsagePanel({ owner }: { owner: string }) {
  const months = useMemo(() => recentMonths(new Date(), 12), []);
  const [month, setMonth] = useState(() => monthKey(new Date()));
  const [usage, setUsage] = useState<CiUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [unrated, setUnrated] = useState(false);
  const [open, setOpen] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    setUsage(null);
    codeApi.ownerCiUsage(owner, month).then(
      async (u) => {
        if (!alive) return;
        setUsage(u);
        setError(null);
        // Runs that cost the owner nothing: look at a few recent ones to say why, plainly.
        const free = u.repos.filter((r) => r.free_runs > 0).slice(0, 3);
        const found = await Promise.all(free.map((r) => codeApi.ciRuns(r.repo, { limit: 20 }).then((l) => l.runs.some(noRates), () => false)));
        if (alive) setUnrated(found.some(Boolean));
      },
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [owner, month]);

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
                Runs are charged for their preparing and running time at their size, at the runner&apos;s provider&apos;s rates plus roll&apos;s{" "}
                {usage.markup_percent}% markup: never the wait for room or the image pull. Skipped, reused and deferred checks are free.
              </p>
              {unrated && (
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
                        <th className="hidden py-1.5 pr-3 text-right font-normal md:table-cell">Cost</th>
                        <th className="hidden py-1.5 pr-3 text-right font-normal md:table-cell">Markup</th>
                        <th className="py-1.5 text-right font-normal">Total</th>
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
              {usage.totals.roll_cost_nanos > 0 && (
                <p className="text-[11.5px] text-subtle">roll&apos;s own failures and probes cost roll {formatNanos(usage.totals.roll_cost_nanos)}; never charged to you.</p>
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
