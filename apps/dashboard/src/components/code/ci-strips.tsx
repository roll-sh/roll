import { type CSSProperties } from "react";
import { Link } from "@/components/link";
import { listHead } from "@/components/repo/list-look";
import { runHref } from "@/components/repo/paths";
import type { Run } from "@/lib/code-api";
import { formatMs, isLive, outcomeWords, runDuration, runFor } from "@/lib/ci-runs";
import { ago } from "@/lib/time";

/** So many of a check's runs stand beside each other. */
const MOST = 30;
const middle = (all: number[]) => all.toSorted((a, b) => a - b)[all.length >> 1];

/** Each check's last runs, oldest first: how long each took is its height, and only one that failed has a colour. */
export function CheckStrips({ repo, runs, now, pick }: { repo: string; runs: readonly Run[]; now: number; /** Shows only that check's runs. */ pick: (check: string) => void }) {
  const by = new Map<string, Run[]>();
  // One that was decided without running says nothing about the check.
  for (const r of runs) if (isLive(r) || r.status === "success" || r.status === "failure") by.set(r.check, [...(by.get(r.check) ?? []), r]);
  // With one run each there's nothing to compare yet.
  if (![...by.values()].some((all) => all.length > 1)) return null;
  return (
    <section aria-label="How each check does">
      <h2 className={listHead}>Checks</h2>
      <ul className="py-1">
        {[...by].map(([check, all]) => {
          const last = all.slice(0, MOST).toReversed();
          const took = last.flatMap((r) => runDuration(r) ?? []);
          const top = Math.max(1, ...took);
          const ended = last.filter((r) => !isLive(r));
          const failed = ended.filter((r) => r.status === "failure").length;
          return (
            <li key={check} className="grid min-h-12 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-6 rounded-lg px-3 text-[13px] sm:grid-cols-[minmax(0,12rem)_minmax(0,1fr)_9rem_7rem]">
              <button onClick={() => pick(check)} title={`Only ${check}`} className="min-h-6 min-w-0 justify-self-start truncate text-left text-[13.5px] font-medium hover:underline">
                {check}
              </button>
              <span className="flex h-7 items-stretch max-sm:hidden">
                {last.map((r) => {
                  const ms = runDuration(r);
                  const says = `${outcomeWords(r).label}${ms === null ? "" : ` in ${formatMs(ms)}`}, ${runFor(r)}, ${ago(r.created_at, now)}`;
                  return (
                    <Link key={r.number} href={runHref(repo, r.number)} title={says} aria-label={`${check} ${says}`} className="group flex w-2 min-w-0 items-end pr-0.5">
                      <span
                        style={{ "--high": `${isLive(r) || ms === null ? 25 : Math.max(12, (ms / top) * 100)}%` } as CSSProperties}
                        className={`h-(--high) w-full rounded-[2px] transition-colors ${isLive(r) ? "animate-pulse bg-accent motion-reduce:animate-none" : r.status === "failure" ? "bg-danger" : "bg-fg/20 group-hover:bg-fg/50"}`}
                      />
                    </Link>
                  );
                })}
              </span>
              <span className="text-right text-muted tabular-nums max-sm:hidden">{took.length > 0 && `usually ${formatMs(middle(took))}`}</span>
              <span className={`text-right tabular-nums ${failed ? "text-danger" : "text-muted"}`}>{failed ? `${failed} of ${ended.length} failed` : `${ended.length} passed`}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
