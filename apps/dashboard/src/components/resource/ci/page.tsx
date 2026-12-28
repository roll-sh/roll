import { ArrowUpRight } from "lucide-react";
import type { ReactNode } from "react";
import { CiDays } from "@/components/ci/ci-days";
import { canMove, Jobs, moveSaid, useMove } from "@/components/ci/jobs";
import { CI_RAN, ciLook, ciOf, minutesSaid, type CiRan } from "@/lib/ci-ran";
import { codeApi, type OwnerRepoActions } from "@/lib/code-api";
import { ahead, setKnown, useKnown } from "@/lib/known";
import { agoMs } from "@/lib/time";
import { ResourcePage } from "../head";
import type { KindPage, PageProps } from "../page";
import { Button, Failed, Heard, Say } from "../states";
import { inList } from "./look";

const MONTH = new Intl.DateTimeFormat("en-US", { month: "long", timeZone: "UTC" });

/** A GitHub repository's CI on roll: the month, a bar a day, and which of its jobs run here. Its runs and their logs are on GitHub. */
function Page({ card }: PageProps) {
  const repo = card.ref;
  const ran = useKnown<CiRan>(CI_RAN, { every: 15_000 });
  const { ran: its, owner } = ciOf(ran.value, repo);
  const path = owner ? `/v1/code/owners/${encodeURIComponent(owner)}/ci/actions/repos?q=${encodeURIComponent(repo)}` : null;
  const list = useKnown<OwnerRepoActions>(path, { every: 60_000, read: () => codeApi.ciRepos(owner!, repo) });
  const jobs = list.value && inList(list.value, repo);
  const { move, busy, error } = useMove(owner, repo, (r) => {
    if (path) setKnown<OwnerRepoActions>(path, (was) => ({ ...was, repos: was.repos.map((x) => (x.repo === r.repo ? r : x)) }));
  });
  const look = ran.value && (ciLook(its, jobs) ?? { says: owner ? "" : "GitHub isn't connected", tone: "quiet" as const });
  const github = `https://github.com/${repo}/actions`;
  const figures: [name: string, value: ReactNode, hint?: string][] = [
    [`Minutes in ${MONTH.format(new Date())}`, minutesSaid(its?.minutes ?? 0)],
    ["Running now", (its?.running ?? 0).toLocaleString("en-US")],
    ...(its && its.price_nanos !== null ? [["Cost", `$${(its.price_nanos / 1e9).toFixed(2)}`, "before free minutes"] as [string, ReactNode, string]] : []),
    ["Last ran", its?.running ? "Now" : its?.last_at ? agoMs(its.last_at) : "Never"],
  ];
  return (
    <ResourcePage
      where={`github.com/${repo}`}
      state={look?.says}
      tone={look?.tone}
      main={
        jobs?.pull ? (
          <a data-main="" className="rp-button" href={jobs.pull.url} target="_blank" rel="noopener noreferrer">
            Merge #{jobs.pull.number} on GitHub <ArrowUpRight />
          </a>
        ) : jobs && canMove(jobs) ? (
          <Button data-main="" disabled={busy} onClick={move}>
            {busy ? "Opening the pull request…" : moveSaid(jobs)}
          </Button>
        ) : (
          <a className="rp-button" href={github} target="_blank" rel="noopener noreferrer">
            Runs on GitHub <ArrowUpRight />
          </a>
        )
      }
      places={{
        overview: (
          <Heard of={ran} what="what ran">
            {() => (
              <div className="mx-auto w-full max-w-[984px] px-(--pad) pt-6 pb-10 text-[13px]">
                {error && (
                  <p role="alert" className="mb-5 text-danger">
                    {error}
                  </p>
                )}
                <dl className="flex flex-wrap gap-x-12 gap-y-5">
                  {figures.map(([name, value, hint]) => (
                    <div key={name}>
                      <dt className="text-[12.5px] text-muted">{name}</dt>
                      <dd className="mt-0.5 text-[24px] leading-8 font-[530] tracking-[-0.04em] tabular-nums">
                        {value} {hint && <span className="text-[12px] font-normal tracking-normal text-subtle">{hint}</span>}
                      </dd>
                    </div>
                  ))}
                </dl>
                <div className="mt-7">
                  <CiDays days={its?.days ?? []} height={128} />
                </div>
                <h2 className="mt-10 mb-1.5 text-[15px] font-[555] tracking-[-0.025em]">Jobs</h2>
                {!owner ? (
                  <Say title={`GitHub's ${repo.split("/")[0]} isn't connected`}>It was disconnected from roll, or its owner here isn&apos;t one of yours.</Say>
                ) : list.error && !list.value ? (
                  <Failed what="its workflows" error={list.error} again={list.again} />
                ) : jobs ? (
                  <Jobs repo={jobs} />
                ) : (
                  list.value && <p className="text-muted">No workflows on GitHub.</p>
                )}
              </div>
            )}
          </Heard>
        ),
      }}
    />
  );
}

export default { Page, before: () => ahead(CI_RAN) } satisfies KindPage;
