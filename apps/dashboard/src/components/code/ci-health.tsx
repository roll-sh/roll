import { CircleAlert, CircleCheck } from "lucide-react";
import { Link } from "@/components/link";
import { changesetHref, workHref } from "@/components/repo/paths";
import type { CiView, Green } from "@/lib/code-api";
import { formatMs, formatNanos } from "@/lib/ci-runs";

/**
 * Where a repo stands, over its runs: the newest commit where everything passed (`refs/green/…`),
 * what's broken since, and what roll didn't have to run, with how often it was wrong about that.
 */

const n = (x: number) => x.toLocaleString("en-US");

function Fact({ value, label, title }: { value: string; label: string; title?: string }) {
  return (
    <div className="min-w-0" title={title}>
      <dd className="font-mono text-[15px] tabular-nums">{value}</dd>
      <dt className="text-[11.5px] text-subtle">{label}</dt>
    </div>
  );
}

export function CiHealth({ repo, green, counters }: { repo: string; green: Green | null; counters: CiView["counters"] | null }) {
  const spared = counters ? counters.skipped + counters.reused + counters.tested_tree : 0;
  const decided = counters ? spared + counters.ran : 0;
  if (!green?.green && spared === 0) return null;
  const commit = green?.green;
  return (
    <section aria-label="Where it stands" className="flex flex-wrap items-center justify-between gap-x-10 gap-y-4 rounded-xl border border-line bg-panel px-5 py-4">
      {commit && (
        <div className="flex min-w-0 gap-2.5">
          {green.broken.length > 0 ? <CircleAlert className="mt-0.5 size-4 shrink-0 text-danger" strokeWidth={1.5} /> : <CircleCheck className="mt-0.5 size-4 shrink-0 text-ok" strokeWidth={1.5} />}
          <div className="min-w-0 text-[13px]">
            {green.broken.length > 0 ? (
              <p>
                <span className="font-mono">{green.branch}</span> is broken:{" "}
                {green.broken.slice(0, 3).map((b, i) => (
                  <span key={b.number}>
                    {i > 0 && ", "}
                    <Link href={workHref(repo, b.number)} className="text-accent hover:underline">
                      {b.title}
                    </Link>
                  </span>
                ))}
              </p>
            ) : (
              <p>
                <span className="font-mono">{green.branch}</span> {green.behind ? "passed" : "is green"}
                {!!green.behind && <span className="text-muted">, {green.behind === 1 ? "1 newer landing is" : `${n(green.behind)} newer landings are`} still being checked</span>}
              </p>
            )}
            <p className="truncate text-[12px] text-subtle" title={commit.summary ?? undefined}>
              {green.broken.length > 0 ? "New work starts at the last green commit, " : "Green at "}
              <Link href={changesetHref(repo, commit.changeset)} className="font-mono hover:text-fg">
                {(commit.git ?? commit.changeset.replace(/^cs_/, "")).slice(0, 8)}
              </Link>
              {commit.summary && ` ${commit.summary}`}
            </p>
          </div>
        </div>
      )}
      {counters && spared > 0 && (
        <dl className="flex flex-wrap gap-x-8 gap-y-3">
          <Fact value={`${n(spared)} of ${n(decided)}`} label="checks didn't need to run" title="Skipped, still valid, or already passed on the same files" />
          <Fact value={formatMs(counters.saved_ms)} label="of run time avoided" title="Each avoided run at that check's average time" />
          {counters.saved_nanos !== null && counters.saved_nanos > 0 && <Fact value={`about ${formatNanos(counters.saved_nanos)}`} label="saved" title="That time at what this repository's runs have cost" />}
          {counters.audited > 0 && <Fact value={`${n(counters.audit_wrong)} of ${n(counters.audited)}`} label="times roll was wrong" title="roll runs some still-valid checks anyway, at its own cost, to test its answer" />}
        </dl>
      )}
    </section>
  );
}
