import { useLocation, useNavigate } from "@tanstack/react-router";
import { ArrowRight, Plus } from "lucide-react";
import { useCallback, useRef } from "react";
import { Link } from "@/components/link";
import { formatUsd } from "@/lib/billing-api";
import { CI_RAN, minutesSaid, type CiRan } from "@/lib/ci-ran";
import type { CiUsage } from "@/lib/code-api";
import { useKnown } from "@/lib/known";
import { CI_MINUTE } from "@/lib/marketing";
import { callQuiet } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { cardHref } from "../resource/address";
import { Face } from "../resource/face";
import { Meter } from "../ui";
import { Later, Part, Section } from "../workspace/home-parts";
import { MakeDialog } from "../workspace/make-dialog";
import { CiDays, daysOf } from "./ci-days";
import { CiSetup } from "./ci-setup";

/** Where Home opens the setup. */
const SETUP = "/dashboard?ci";
const ROOM = 5;

/**
 * Home's CI: the month's minutes against the plan's free ones, a bar a day, and each repository's
 * part, which opens its card. Before anything ran it's one line and the way to set it up, and it isn't
 * there at all on a roll with no machines for it.
 */
export function HomeCi({ owners, projects, scope }: { owners: readonly string[]; projects: readonly WorkspaceProject[]; scope: string }) {
  const ran = useKnown<CiRan>(CI_RAN, { every: 30_000, read: () => callQuiet<CiRan>(CI_RAN) });
  const repos = ran.value?.repos.filter((r) => owners.includes(r.owner)).sort((a, b) => b.minutes - a.minutes || b.running - a.running);
  // The free minutes are one owner's, and only theirs to see who manage it.
  const whose = new Set(repos?.map((r) => r.owner));
  const owner = whose.size === 1 && repos?.[0].price_nanos !== null ? repos![0].owner : null;
  const usage = `/v1/code/owners/${encodeURIComponent(owner ?? "")}/ci/usage`;
  const plan = useKnown<CiUsage>(owner && usage, { read: () => callQuiet<CiUsage>(usage) }).value?.plan;
  const n = repos ? Math.min(repos.length, ROOM) || Number(ran.value!.available) : ran.error ? null : undefined;
  return (
    <Later part={`${scope}/ci`} title="CI" n={n} row="h-9">
      {repos?.length ? <Used repos={repos} plan={plan} projects={projects} /> : <Unused on={ran.value?.accounts.find((a) => a.on && owners.includes(a.owner))?.account} />}
    </Later>
  );
}

function Used({ repos, plan, projects }: { repos: CiRan["repos"]; plan?: CiUsage["plan"]; projects: readonly WorkspaceProject[] }) {
  const running = repos.reduce((n, r) => n + r.running, 0);
  const minutes = repos.reduce((n, r) => n + r.minutes, 0);
  const past = plan ? Math.max(0, plan.used_minutes - plan.free_minutes) : 0;
  const most = Math.max(1, ...repos.map((r) => r.minutes));
  const placed = new Map(projects.flatMap((p) => p.resources.flatMap((r) => (r.kind === "ci" ? [[r.ref.toLowerCase(), { project: p.id, key: `ci:${r.ref}` }] as const] : []))));
  const rest = repos.length - ROOM;
  return (
    <Section
      title="CI"
      aside={
        <>
          {running > 0 && <i aria-hidden className="size-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />}
          {running > 0 ? `${running.toLocaleString("en-US")} running now` : "Nothing running"}
        </>
      }
    >
      <p className="flex flex-wrap items-baseline gap-x-2">
        <span className="text-[26px] leading-[34px] font-[530] tracking-[-0.04em] tabular-nums">{minutesSaid(minutes)}</span>
        <span className="text-[12.5px] text-muted">{plan ? `minutes this month, ${plan.free_minutes.toLocaleString("en-US")} are free` : "minutes this month"}</span>
      </p>
      {plan && (
        <div className="mt-2">
          <Meter value={plan.used_minutes} max={plan.free_minutes} />
          {past > 0 && !plan.stops && <p className="mt-2 text-[12.5px] text-muted tabular-nums">{minutesSaid(past)} past the free ones, {formatUsd((past * Number(CI_MINUTE)).toFixed(4))} so far.</p>}
          {past >= 0 && plan.stops && plan.used_minutes >= plan.free_minutes && <p className="mt-2 text-[12.5px] text-muted">The free minutes are used up. Jobs wait for a paid plan, or for next month.</p>}
        </div>
      )}
      <div className="mt-4">
        <CiDays days={daysOf(repos)} />
      </div>
      <ul className="mt-3">
        {repos.slice(0, ROOM).map((r) => {
          const at = placed.get(r.repo.toLowerCase());
          return (
            <li key={r.repo}>
              <Link href={cardHref(at?.project ?? "", at?.key ?? `ci:${r.repo}`)} title={r.repo} className="-mx-2 flex h-9 items-center gap-3 rounded-lg px-2 text-[13px] transition-colors duration-150 hover:bg-fg/[0.05]">
                <Face kind="ci" size={17} />
                <span className="flex w-[116px] shrink-0 items-center gap-2">
                  <span className="truncate">{r.repo.split("/").pop()}</span>
                  {r.running > 0 && <i role="img" aria-label="running" className="size-1.5 shrink-0 rounded-full bg-accent" />}
                </span>
                <Part part={r.minutes / most} color="var(--kind-ci)" />
                <span className="w-[62px] shrink-0 text-right tabular-nums">
                  {minutesSaid(r.minutes)} <span className="text-subtle">min</span>
                </span>
              </Link>
            </li>
          );
        })}
      </ul>
      <Link href={SETUP} className="-mx-2 flex h-9 items-center gap-3 rounded-lg px-2 text-[13px] text-muted transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg">
        <Plus className="size-[17px]" strokeWidth={1.5} /> {rest > 0 ? `${rest.toLocaleString("en-US")} more, or add one` : "Add a repository"}
      </Link>
    </Section>
  );
}

/** `on`: the GitHub organisation whose jobs would run here already. */
function Unused({ on }: { on?: string }) {
  return (
    <Section title="CI">
      <p className="text-[13px] leading-relaxed text-muted">{on ? `On for ${on}. Its minutes show up here with the first job.` : `Run your GitHub Actions on roll's machines, $${CI_MINUTE} a minute. Your code stays on GitHub.`}</p>
      <Link href={SETUP} className="mt-3 inline-flex h-8 items-center gap-1.5 rounded-lg border border-line-2 bg-raised px-3 text-[13px] font-medium transition-colors duration-150 hover:border-line-3">
        {on ? "Add a repository" : "Set up CI"} <ArrowRight className="size-3.5" strokeWidth={1.5} />
      </Link>
    </Section>
  );
}

/** The setup over Home, for as long as the address asks for it. */
export function HomeCiSetup({ owners }: { owners: readonly string[] }) {
  const open = useLocation({ select: (l) => "ci" in (l.search as object) });
  const navigate = useNavigate();
  const close = useCallback(() => {
    const rest = new URLSearchParams(window.location.search);
    rest.delete("ci");
    void navigate({ href: window.location.pathname + (rest.size ? `?${rest}` : ""), replace: true });
  }, [navigate]);
  // As it closes the address says nothing of it any more.
  const shown = useRef(owners);
  if (open) shown.current = owners;
  return (
    <MakeDialog open={open} label="CI" onClose={close}>
      <CiSetup owners={shown.current} returnTo={SETUP} onClose={close} />
    </MakeDialog>
  );
}
