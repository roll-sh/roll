import { ArrowUpRight, Check, LoaderCircle, Search } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { codeApi, type OwnerGithub, type OwnerRepoActions, type RepoActions } from "@/lib/code-api";
import { githubReturn, leaveFor, tidyGithubReturn } from "@/lib/github-trip";
import { CI_MINUTE } from "@/lib/marketing";
import { loadOrgs } from "@/lib/org-scope";
import { AppShell } from "../app-shell";
import { More } from "../code/ci-receipt";
import { GitHubMark } from "../code/shared";
import { GithubPick } from "../workspace/github-import";
import { btn, Connecting, LoadError, Meter, panel, primary } from "../ui";
import { Machines } from "./machines";
import { RepoRow } from "./repo-row";
import { useCi, useCiOwner, type Ci } from "./use-ci";

/**
 * CI (docs/code/ci-actions.md): the GitHub Actions jobs of the owner's repositories on roll's
 * machines. Three steps, and only the next one asks for anything: connect GitHub, pick a
 * repository, merge its pull request. The repositories stay on GitHub, and none has to be on roll.
 */
export function CiPage() {
  const owner = useCiOwner();
  return (
    <AppShell crumb="CI">
      {owner ? <Page key={owner} owner={owner} /> : owner === undefined ? <Connecting shape="lines" rows={4} label="Reading your CI…" /> : <><Title /><LoadError what="Your organisation" error="roll didn't answer." onRetry={() => void loadOrgs()} className="mt-6" /></>}
    </AppShell>
  );
}

function Title({ children }: { children?: ReactNode }) {
  return (
    <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-3">
      <div className="min-w-0">
        <h1 className="text-[26px] leading-[1.15] font-semibold tracking-[-0.045em]">CI</h1>
        <p className="mt-1.5 text-[13.5px] text-muted">Your GitHub Actions on roll&rsquo;s machines. Everything else stays on GitHub.</p>
      </div>
      {children}
    </div>
  );
}

/** What each of its repositories is to the page. */
const moved = (r: RepoActions) => r.on && r.here > 0 && r.moves.length === 0 && !r.pull;
const movable = (r: RepoActions) => !moved(r) && r.needs !== "public" && (!!r.pull || r.moves.length > 0 || r.here > 0);

function Page({ owner }: { owner: string }) {
  const [q, setQ] = useState("");
  const ci = useCi(owner, q);
  // How a trip to GitHub ended, read before the address is tidied.
  const [back] = useState(() => (typeof window === "undefined" ? null : githubReturn(window.location.search)));
  useEffect(() => tidyGithubReturn(), []);
  const { github, list, error } = ci;
  if (!github) return error ? <><Title /><LoadError what="CI" error={error} onRetry={ci.reload} className="mt-6" /></> : <><Title /><div className="mt-8"><Connecting shape="lines" rows={4} label="Reading your CI…" /></div></>;

  const repos = list?.repos ?? [];
  const here = repos.filter(moved);
  const ready = repos.filter(movable).sort((a, b) => Number(!!b.pull) - Number(!!a.pull));
  const stays = repos.filter((r) => !moved(r) && !movable(r));
  const connected = github.connections.length > 0;
  const step = !connected ? 0 : ready.some((r) => r.pull) ? 2 : 1;
  const searches = q !== "" || repos.length > 8 || (list?.more ?? 0) > 0;
  const blocked = list && blocker(list, owner);

  return (
    <>
      <Title>
        {connected && (
          <span className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px]">
            {github.connections.map((c) => (
              <a key={c.installation_id} href={c.manage_url ?? undefined} target="_blank" rel="noopener noreferrer" title="Manage on GitHub" className="flex items-center gap-1.5 text-muted transition-colors hover:text-fg">
                <GitHubMark className="size-4" /> {c.account} <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
              </a>
            ))}
          </span>
        )}
      </Title>
      {here.length > 0 ? <Now ci={ci} /> : <Steps at={step} />}

      {!connected ? (
        <Connect owner={owner} github={github} went={back?.outcome === "error" ? back.problem : back?.outcome === "requested" ? "GitHub asked the organisation's owners to approve roll. Once one has, it shows up here." : null} onDone={ci.reload} />
      ) : !list ? (
        <div className="mt-8">{error ? <LoadError what="Your repositories" error={error} onRetry={ci.reload} /> : <Connecting shape="lines" rows={5} label="Reading your workflows on GitHub…" />}</div>
      ) : (
        <div className="mt-8 space-y-8">
          {blocked}
          {searches && (
            <label className={`flex h-9 max-w-sm items-center gap-2 rounded-lg border border-line-2 bg-canvas px-2.5 text-[13px] focus-within:border-line-3`}>
              <Search className="size-4 shrink-0 text-subtle" strokeWidth={1.5} />
              <input value={q} onChange={(e) => setQ(e.target.value)} placeholder="Find a repository" aria-label="Find a repository" spellCheck={false} className="min-w-0 flex-1 bg-transparent outline-none placeholder:text-subtle" />
            </label>
          )}
          <Group title={here.length > 0 ? "Ready to move" : step === 2 ? "Repositories" : "Pick a repository"} repos={ready} owner={owner} onChange={ci.put} opened={here.length === 0} />
          <Group title="On roll" repos={here} owner={owner} onChange={ci.put} />
          {repos.length === 0 && (
            <div className={`${panel} px-5 py-10 text-center`}>
              <p className="text-[15px] font-medium">{q ? `No repository with GitHub Actions matches “${q}”` : "No GitHub Actions yet"}</p>
              {!q && <p className="mx-auto mt-1.5 max-w-md text-[13px] text-muted">roll found no workflows in the repositories it can see. If one is missing, give roll access to it on GitHub.</p>}
              {!q && github.connections[0]?.manage_url && (
                <a href={github.connections[0].manage_url} target="_blank" rel="noopener noreferrer" className={`${btn} mt-4`}>
                  Choose repositories on GitHub <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
                </a>
              )}
            </div>
          )}
          {stays.length > 0 && (
            <More label={`${stays.length.toLocaleString("en-US")} ${stays.length === 1 ? "repository stays" : "repositories stay"} at GitHub`}>
              <div className="pt-3">
                <Group repos={stays} owner={owner} onChange={ci.put} />
              </div>
            </More>
          )}
          {list.more > 0 && !q && <p className="text-[12.5px] text-subtle">These are the 100 you pushed to last. Search finds the other {list.more.toLocaleString("en-US")}.</p>}
          {ci.now?.available && (
            <More label="Machines and prices">
              <div className="pt-3">
                <Machines owner={owner} />
              </div>
            </More>
          )}
        </div>
      )}
    </>
  );
}

const STEPS = [
  ["Connect GitHub", "Your code stays there"],
  ["Pick a repository", "roll opens a pull request"],
  ["Merge it", "Its jobs run on roll"],
] as const;

/** Where they are, until a repository's jobs run here. */
function Steps({ at }: { at: number }) {
  return (
    <ol className="mt-7 grid gap-2 sm:grid-cols-3" aria-label="Setup">
      {STEPS.map(([name, what], i) => (
        <li key={name} aria-current={i === at ? "step" : undefined} className={`flex items-center gap-3 rounded-xl border px-4 py-3 transition-colors duration-200 ${i === at ? "border-line-3 bg-raised inset-shadow-highlight" : "border-line"}`}>
          <span className={`grid size-7 shrink-0 place-items-center rounded-full text-[13px] font-semibold tabular-nums ${i < at ? "bg-ok/15 text-ok" : i === at ? "bg-fg text-bg" : "border border-line-2 text-subtle"}`}>
            {i < at ? <Check className="size-4" strokeWidth={2} aria-label="Done" /> : i + 1}
          </span>
          <span className="min-w-0 leading-tight">
            <span className={`block text-[14px] font-medium ${i > at ? "text-muted" : ""}`}>{name}</span>
            <span className="mt-0.5 block text-[12.5px] text-subtle">{what}</span>
          </span>
        </li>
      ))}
    </ol>
  );
}

/** The one thing to do first, and beside it all that will change. */
function Connect({ owner, github, went, onDone }: { owner: string; github: OwnerGithub; went: string | null; onDone: () => void }) {
  const [leaving, setLeaving] = useState(false);
  const [problem, setProblem] = useState(went);
  const connect = () => {
    setLeaving(true);
    setProblem(null);
    codeApi.ownerGithubConnect(owner, "/dashboard/ci").then(
      ({ url }) => leaveFor(url),
      (e: unknown) => {
        setLeaving(false);
        setProblem(e instanceof Error ? e.message : String(e));
      },
    );
  };
  if (github.pending.length > 0) return <div className="mt-8 max-w-md"><GithubPick owner={owner} pending={github.pending} onDone={onDone} /></div>;
  return (
    <section className={`${panel} mt-4 grid overflow-hidden md:grid-cols-2`}>
      <div className="flex flex-col items-start justify-center gap-5 px-6 py-8 sm:px-8">
        <div>
          <h2 className="text-[20px] leading-tight font-semibold tracking-[-0.035em]">Run the same workflows, for less</h2>
          <p className="mt-2 max-w-sm text-[13.5px] leading-relaxed text-muted">
            roll changes one line per job. Your code, pull requests and results stay on GitHub, and reverting that line goes back.
          </p>
        </div>
        {!github.configured || !github.connect ? (
          <p className="text-[13px] text-muted">GitHub isn&rsquo;t set up on this roll yet.</p>
        ) : github.can_manage ? (
          <button type="button" onClick={connect} disabled={leaving} className={`${primary} h-10 px-4 text-[14px]`}>
            {leaving ? <LoaderCircle className="size-4 animate-spin motion-reduce:animate-none" /> : <GitHubMark className="size-4" />}
            {leaving ? "Opening GitHub…" : "Connect GitHub"}
          </button>
        ) : (
          <p className="text-[13px] text-muted">Ask one of {owner}&rsquo;s admins to connect GitHub here.</p>
        )}
        {problem && (
          <p role="alert" className="text-[13px] text-fg">
            {problem}
          </p>
        )}
      </div>
      <div className="border-t border-line bg-canvas px-6 py-7 md:border-t-0 md:border-l">
        <p className="font-mono text-[12px] text-subtle">.github/workflows/ci.yml</p>
        <pre className="mt-3 overflow-x-auto font-mono text-[13px] leading-7">
          <span className="block px-2 text-muted">{"  test:"}</span>
          <span className="block rounded bg-danger/10 px-2 text-danger">{"-   runs-on: ubuntu-latest"}</span>
          <span className="mt-0.5 block rounded bg-ok/10 px-2 text-ok">{"+   runs-on: roll"}</span>
          <span className="block px-2 text-subtle">{"    steps: the same"}</span>
        </pre>
        <p className="mt-4 text-[13px] text-muted">
          2 vCPU, 8 GB for <span className="font-medium text-fg">${CI_MINUTE} a minute</span>. GitHub charges $0.006.
        </p>
      </div>
    </section>
  );
}

/** Once something runs here: what does now, and the month's free minutes. */
function Now({ ci }: { ci: Ci }) {
  const { now, usage } = ci;
  if (!now) return null;
  const sum = (k: "running" | "starting") => now.sizes.reduce((n, s) => n + s[k], 0);
  const plan = usage?.plan;
  const used = Math.round(plan?.used_minutes ?? 0);
  const said = now.refused_because ? `Jobs wait: ${now.refused_because}.` : now.waits_for_room ? "Some jobs wait: roll's machines are all busy. They start in turn, and waiting is free." : null;
  return (
    <>
      <dl className={`${panel} mt-7 grid divide-line max-sm:divide-y sm:grid-cols-3 sm:divide-x`}>
        <Figure label="Running now" value={sum("running").toLocaleString("en-US")} hint={sum("starting") > 0 ? `${sum("starting")} starting` : "jobs"} />
        <Figure label="At once" value={now.vcpu_limit === null ? "No limit" : now.vcpu_limit.toLocaleString("en-US")} hint={now.vcpu_limit === null ? "on your plan" : "vCPUs on your plan"} />
        {plan && (
          <Figure label="Free minutes this month" value={Math.min(used, plan.free_minutes).toLocaleString("en-US")} hint={`of ${plan.free_minutes.toLocaleString("en-US")}`}>
            <div className="mt-3">
              <Meter value={used} max={plan.free_minutes} />
            </div>
          </Figure>
        )}
      </dl>
      {said && <p className={`mt-3 text-[13px] ${now.refused_because ? "text-danger" : "text-muted"}`}>{said}</p>}
    </>
  );
}

function Figure({ label, value, hint, children }: { label: string; value: string; hint: string; children?: ReactNode }) {
  return (
    <div className="px-5 py-4">
      <dt className="text-[12.5px] text-muted">{label}</dt>
      <dd className="mt-1">
        <span className="text-[26px] leading-9 font-semibold tracking-[-0.045em] tabular-nums">{value}</span> <span className="text-[12.5px] text-subtle">{hint}</span>
        {children}
      </dd>
    </div>
  );
}

function Group({ title, repos, owner, onChange, opened = false }: { title?: string; repos: RepoActions[]; owner: string; onChange: (r: RepoActions) => void; /** The first one shows its jobs. */ opened?: boolean }) {
  if (repos.length === 0) return null;
  return (
    <section aria-label={title}>
      {title && <h2 className="mb-2.5 text-[15px] font-semibold tracking-[-0.02em]">{title}</h2>}
      <ul className={`${panel} divide-y divide-line`}>
        {repos.map((r, i) => (
          <RepoRow key={r.repo} repo={r} owner={owner} onChange={onChange} opened={opened && i === 0} />
        ))}
      </ul>
    </section>
  );
}

/** What keeps every repository from moving, said once with the way on. */
function blocker(list: OwnerRepoActions, owner: string): ReactNode {
  const first = list.repos.find((r) => r.needs && r.needs !== "public" && !moved(r));
  const personal = list.accounts.length > 0 && list.accounts.every((a) => !a.organisation);
  const say = (title: string, why: string, act?: ReactNode) => (
    <section className="flex flex-wrap items-center gap-x-5 gap-y-3 rounded-xl border border-line-3 bg-raised px-5 py-4 inset-shadow-highlight">
      <div className="min-w-60 flex-1">
        <h2 className="text-[14px] font-medium">{title}</h2>
        <p className="mt-1 text-[13px] text-muted">{why}</p>
      </div>
      {act}
    </section>
  );
  if (list.unavailable_because) return say("Not switched on yet", "roll's CI machines aren't on yet. You can see what would move, and the button comes when they are.");
  if (personal) return say("This needs a GitHub organisation", `${list.accounts.map((a) => a.account).join(", ")} is a personal account, and GitHub shares machines only inside an organisation. An organisation is free on GitHub.`);
  switch (first?.needs) {
    case "permission":
      return say(
        "One approval on GitHub",
        `An owner of ${first.account} lets roll add machines and change workflow files. Once, for every repository.`,
        first.approve_url && (
          <a href={first.approve_url} target="_blank" rel="noopener noreferrer" className={primary}>
            Approve on GitHub <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
          </a>
        ),
      );
    case "manager":
      return say("An admin goes first", `One of ${owner}'s admins moves the first repository, because its jobs go on ${owner}'s bill. After that you can too.`);
    case "minutes":
      return say("No minutes left this month", `${first.needs_because}.`);
    default:
      return null;
  }
}
