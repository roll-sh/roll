import { useEffect, useState } from "react";
import { codeApi, type CiEstimate as Estimate } from "@/lib/code-api";
import { formatMs, formatNanos } from "@/lib/ci-runs";
import { More } from "./ci-receipt";

/** Fewer landings than this say nothing about a repository. */
const ENOUGH = 10;

const n = (x: number) => x.toLocaleString("en-US");

/**
 * What running only the needed checks would have saved over the last landings (`GET …/ci/estimate`),
 * as one sentence, and by check. Nothing until roll has watched a check pass.
 */
export function CiEstimate({ repo, newest }: { repo: string; /** The newest run: a new one may change the answer. */ newest: number | null }) {
  const [e, setE] = useState<Estimate | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.ciEstimate(repo).then(
      (v) => alive && setE(v),
      () => alive && setE(null),
    );
    return () => {
      alive = false;
    };
  }, [repo, newest]);
  if (!e || e.landings < ENOUGH || e.every.runs === 0) return null;
  const timed = e.every.ms > 0;
  const less = Math.round(timed ? (1 - e.needed.ms / e.every.ms) * 100 : (1 - e.needed.runs / e.every.runs) * 100);
  return (
    <section aria-label="Estimate" className="rounded-xl border border-line bg-panel px-5 py-4 text-[13px]">
      <p>
        {less > 0 ? (
          <>
            About {less}% less {timed ? "test time" : "to run"}: the last {n(e.landings)} landings needed {n(e.needed.runs)} of their {n(e.every.runs)} check runs.
          </>
        ) : (
          <>The last {n(e.landings)} landings needed all {n(e.every.runs)} of their check runs.</>
        )}
      </p>
      <p className="mt-0.5 text-[12px] text-subtle">
        An estimate, from the files each check used when it last passed{timed && less > 0 && `: ${formatMs(e.needed.ms)} instead of ${formatMs(e.every.ms)}`}
        {e.saved_nanos !== null && e.saved_nanos > 0 && `, about ${formatNanos(e.saved_nanos)} less`}.
      </p>
      <div className="mt-2">
        <More label="By check">
          <ul className="space-y-1 pt-1.5 pl-[18px] text-[12px] text-muted">
            {e.checks.map((c) => (
              <li key={c.name}>
                <span className="font-mono">{c.name}</span>
                <span className="text-subtle">
                  : {c.needed === null ? "not known until it passes once" : `needed for ${n(c.needed)} of ${n(e.landings)}`}
                  {c.mean_ms !== null && `, ${formatMs(c.mean_ms)} each`}
                </span>
                {c.always_runs && <span className="block text-subtle">Always runs: {c.always_runs}</span>}
              </li>
            ))}
          </ul>
        </More>
      </div>
    </section>
  );
}
