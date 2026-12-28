import { ArrowUpRight, LoaderCircle, SlidersHorizontal } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { CI_RAN, type CiRan } from "@/lib/ci-ran";
import { codeApi, type OwnerGithub, type OwnerRepoActions, type RepoActions } from "@/lib/code-api";
import { githubReturn, leaveFor, tidyGithubReturn } from "@/lib/github-trip";
import { useKnown } from "@/lib/known";
import { CI_MINUTE } from "@/lib/marketing";
import { More } from "../code/ci-receipt";
import { GitHubMark } from "../code/shared";
import { Select } from "../agents/ui/select";
import { LoadError, primary } from "../ui";
import { GithubPick } from "../workspace/github-import";
import { FootButton, Group, MakeHead, PickFoot, PickRowsLoading, SearchField } from "../workspace/pick-row";
import { Machines } from "./machines";
import { RepoRow } from "./repo-row";
import { useCi } from "./use-ci";

/** The project it was opened in, whose canvas gets the repository's card. */
export type CiProject = {
  /** What its apps are built from, as GitHub calls them (lower case): those come first. */
  repos: ReadonlySet<string>;
  /** Its card is on a canvas, this project's or another one's. */
  placed: (repo: string) => boolean;
  add: (repo: string) => void;
};

/**
 * Setting CI up (docs/code/ci-actions.md), in one popup on Home and on a project's canvas: connect
 * GitHub, pick a repository, merge its pull request. The repositories stay on GitHub, and none has
 * to be on roll. `owners`: whose GitHub it may be about; a trip to GitHub comes back to `returnTo`.
 */
export function CiSetup({ owners, returnTo, project, onClose }: { owners: readonly string[]; returnTo: string; project?: CiProject; onClose: () => void }) {
  const ran = useKnown<CiRan>(CI_RAN);
  const [picked, setPicked] = useState<string>();
  const owner = picked ?? (owners.length > 1 && !ran.value && !ran.error ? undefined : (owners.find((o) => ran.value?.accounts.some((a) => a.owner === o)) ?? owners[0]));
  return (
    <>
      <MakeHead title="CI" sub={`Your GitHub Actions on roll's machines, $${CI_MINUTE} a minute`} onClose={onClose} />
      {owners.length > 1 && owner && (
        <div className="flex items-center gap-2.5 px-4 pb-2.5 text-[12.5px] text-muted">
          For <Select label="Whose GitHub" value={owner} onChange={setPicked} options={owners.map((o) => ({ value: o, label: o }))} className="w-48" />
        </div>
      )}
      {owner ? <Setup key={owner} owner={owner} returnTo={returnTo} project={project} changed={ran.again} /> : <Reading />}
    </>
  );
}

const Reading = () => (
  <div aria-busy="true" className="px-1.5 pb-3">
    <PickRowsLoading rows={4} />
  </div>
);

/** What each of its repositories is to the list. */
const moved = (r: RepoActions) => r.on && r.here > 0 && r.moves.length === 0 && !r.pull;
const movable = (r: RepoActions) => !moved(r) && r.needs !== "public" && (!!r.pull || r.moves.length > 0 || r.here > 0);

function Setup({ owner, returnTo, project, changed }: { owner: string; returnTo: string; project?: CiProject; changed: () => Promise<void> }) {
  const [q, setQ] = useState("");
  const [machines, setMachines] = useState(false);
  const ci = useCi(owner, q);
  // How a trip to GitHub ended, read before the address is tidied.
  const [back] = useState(() => githubReturn(window.location.search));
  useEffect(() => tidyGithubReturn(), []);
  const { github, list, error } = ci;
  const failed = (what: string) => (
    <div className="px-4 pb-4">
      <LoadError what={what} error={error!} onRetry={ci.reload} />
    </div>
  );
  if (!github) return error ? failed("CI") : <Reading />;
  if (!github.connections.length)
    return <Connect owner={owner} github={github} returnTo={returnTo} went={back?.outcome === "error" ? back.problem : back?.outcome === "requested" ? "GitHub asked the organisation's owners to approve roll. Once one has, it shows up here." : null} onDone={ci.reload} />;
  if (!list) return error ? failed("Your repositories") : <Reading />;

  const mine = (r: RepoActions) => Number(!!project?.repos.has(r.repo.toLowerCase()));
  const first = (a: RepoActions, b: RepoActions) => mine(b) - mine(a);
  const here = list.repos.filter(moved).sort(first);
  const ready = list.repos.filter(movable).sort((a, b) => Number(!!b.pull) - Number(!!a.pull) || first(a, b));
  const stays = list.repos.filter((r) => !moved(r) && !movable(r));
  const put = (r: RepoActions) => {
    ci.put(r);
    void changed();
    if (project && !project.placed(r.repo)) project.add(r.repo);
  };
  const rows = (repos: RepoActions[], opened = false) => (
    <ul className="divide-y divide-line border-y border-line">
      {repos.map((r, i) => (
        <RepoRow key={r.repo} repo={r} owner={owner} onChange={put} opened={opened && i === 0} add={project && !project.placed(r.repo) ? () => project.add(r.repo) : undefined} />
      ))}
    </ul>
  );
  const { manage_url } = github.connections[0];
  return (
    <>
      {(q !== "" || list.repos.length > 8 || list.more > 0) && <SearchField value={q} onChange={setQ} onEnter={() => {}} placeholder="Find a repository" label="Find a repository" />}
      <div className="min-h-0 flex-1 overflow-y-auto pb-3 [scrollbar-width:thin]">
        <Blocker list={list} owner={owner} />
        {ready.length > 0 && <Part title={here.length || ready.some((r) => r.pull) ? "Ready to move" : "Pick a repository"}>{rows(ready, true)}</Part>}
        {here.length > 0 && <Part title="On roll">{rows(here)}</Part>}
        {list.repos.length === 0 && (
          <div className="px-6 py-8 text-center">
            <p className="text-[14px] font-medium">{q ? `No repository with GitHub Actions matches “${q}”` : "No GitHub Actions yet"}</p>
            {!q && <p className="mx-auto mt-1.5 max-w-sm text-[13px] text-muted">roll found no workflows in the repositories it can see. If one is missing, give roll access to it on GitHub.</p>}
          </div>
        )}
        {stays.length > 0 && (
          <div className="px-4 pt-3">
            <More label={`${stays.length.toLocaleString("en-US")} ${stays.length === 1 ? "repository stays" : "repositories stay"} at GitHub`}>
              <div className="-mx-4 pt-3">{rows(stays)}</div>
            </More>
          </div>
        )}
        {list.more > 0 && !q && <p className="px-4 pt-3 text-[12.5px] text-subtle">These are the 100 you pushed to last. Search finds the other {list.more.toLocaleString("en-US")}.</p>}
        {machines && (
          <div className="px-4 pt-4">
            <Machines owner={owner} />
          </div>
        )}
      </div>
      <PickFoot>
        {manage_url && (
          <a href={manage_url} target="_blank" rel="noopener noreferrer" className="flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-[12.5px] text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg">
            <GitHubMark className="size-3.5" /> {github.connections.map((c) => c.account).join(", ")} <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
          </a>
        )}
        {ci.now?.available && (
          <FootButton icon={<SlidersHorizontal strokeWidth={1.5} />} end onClick={() => setMachines(!machines)}>
            Machines and prices
          </FootButton>
        )}
      </PickFoot>
    </>
  );
}

const Part = ({ title, children }: { title: string; children: ReactNode }) => (
  <section aria-label={title}>
    <div className="px-2">
      <Group>{title}</Group>
    </div>
    {children}
  </section>
);

/** The one thing to do first, and all that will change. */
function Connect({ owner, github, returnTo, went, onDone }: { owner: string; github: OwnerGithub; returnTo: string; went: string | null; onDone: () => void }) {
  const [leaving, setLeaving] = useState(false);
  const [problem, setProblem] = useState(went);
  const connect = () => {
    setLeaving(true);
    setProblem(null);
    codeApi.ownerGithubConnect(owner, returnTo).then(
      ({ url }) => leaveFor(url),
      (e: unknown) => {
        setLeaving(false);
        setProblem(e instanceof Error ? e.message : String(e));
      },
    );
  };
  if (github.pending.length > 0) return <div className="px-1.5 pb-2"><GithubPick owner={owner} pending={github.pending} onDone={onDone} /></div>;
  return (
    <div className="px-4 pb-4">
      <div className="rounded-xl border border-line-2 bg-canvas px-3 py-3.5">
        <p className="px-2 font-mono text-[11.5px] text-subtle">.github/workflows/ci.yml</p>
        <pre className="mt-2 overflow-x-auto font-mono text-[13px] leading-7">
          <span className="block px-2 text-muted">{"  test:"}</span>
          <span className="block rounded bg-danger/10 px-2 text-danger">{"-   runs-on: ubuntu-latest"}</span>
          <span className="mt-0.5 block rounded bg-ok/10 px-2 text-ok">{"+   runs-on: roll"}</span>
          <span className="block px-2 text-subtle">{"    steps: the same"}</span>
        </pre>
      </div>
      <p className="mt-3.5 text-[13px] leading-relaxed text-muted">
        One line changes per job, in a pull request you merge. Your code and results stay on GitHub. A machine with 2 vCPU and 8 GB is <span className="font-medium text-fg">${CI_MINUTE} a minute</span>; GitHub charges $0.006.
      </p>
      <div className="mt-4">
        {!github.configured || !github.connect ? (
          <p className="text-[13px] text-muted">GitHub isn&rsquo;t set up on this roll yet.</p>
        ) : github.can_manage ? (
          <button type="button" onClick={connect} disabled={leaving} className={`${primary} h-10 w-full justify-center text-[14px]`}>
            {leaving ? <LoaderCircle className="size-4 animate-spin motion-reduce:animate-none" /> : <GitHubMark className="size-4" />}
            {leaving ? "Opening GitHub…" : "Connect GitHub"}
          </button>
        ) : (
          <p className="text-[13px] text-muted">Ask one of {owner}&rsquo;s admins to connect GitHub here.</p>
        )}
      </div>
      {problem && (
        <p role="alert" className="mt-3 text-[13px] text-fg">
          {problem}
        </p>
      )}
    </div>
  );
}

/** What keeps every repository from moving, said once with the way on. */
function Blocker({ list, owner }: { list: OwnerRepoActions; owner: string }) {
  const first = list.repos.find((r) => r.needs && r.needs !== "public" && !moved(r));
  const personal = list.accounts.length > 0 && list.accounts.every((a) => !a.organisation);
  const say = (title: string, why: string, act?: ReactNode) => (
    <section className="mx-4 mb-2 flex flex-wrap items-center gap-x-4 gap-y-3 rounded-xl border border-line-3 bg-raised px-4 py-3 inset-shadow-highlight">
      <div className="min-w-52 flex-1">
        <h3 className="text-[13.5px] font-medium">{title}</h3>
        <p className="mt-0.5 text-[12.5px] leading-relaxed text-muted">{why}</p>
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
