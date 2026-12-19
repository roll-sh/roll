import { ArrowUpRight, LoaderCircle } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { codeApi, type OwnerGithub } from "@/lib/code-api";
import { githubReturn, leaveFor, tidyGithubReturn } from "@/lib/github-trip";
import { GithubPick } from "../workspace/github-import";
import { btn, Panel, primary } from "../ui";
import { GitHubMark } from "./shared";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Who imports through a bound installation (docs/code/http-api.md, "GitHub"): the owner's reach, said plainly. */
const REACH = "Everyone who can write here can import any repository this installation reaches, private ones included.";
const SELECTED = "To keep it to the ones meant for roll, choose “Only selected repositories” on GitHub.";

/**
 * The owner's one GitHub connection (docs/code/http-api.md, "GitHub"): an installation of roll's
 * App bound to the owner, which everyone in it (teammates and bots) lists and imports through.
 * One row: "Connected to GitHub as acme (12 repositories) · Manage on GitHub"; unconnected, its
 * managers install roll's App from here (and see the bots waiting for it). Both say who imports
 * through it.
 */
export function GithubConnection({ owner }: { owner: string }) {
  const [state, setState] = useState<OwnerGithub | null>(null);
  const [problem, setProblem] = useState<string | null>(() => {
    const back = typeof window === "undefined" ? null : githubReturn(window.location.search);
    return back?.outcome === "error" ? back.problem : null;
  });
  const [leaving, setLeaving] = useState(false);
  const [tick, setTick] = useState(0);
  useEffect(() => tidyGithubReturn(), []);
  useEffect(() => {
    let live = true;
    codeApi.ownerGithub(owner).then(
      (g) => live && setState(g),
      () => live && setState(null),
    );
    return () => {
      live = false;
    };
  }, [owner, tick]);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  if (!state?.configured) return null;

  const connect = () => {
    setLeaving(true);
    setProblem(null);
    const here = `${window.location.pathname}${window.location.search}`;
    codeApi.ownerGithubConnect(owner, here).then(
      ({ url }) => leaveFor(url),
      (e: unknown) => {
        setLeaving(false);
        setProblem(message(e));
      },
    );
  };
  const waiting = state.waiting.map((w) => `@${w.bot}`);

  return (
    <Panel title="GitHub">
      <div className="space-y-3 px-5 py-4">
        {state.connections.length > 0 ? (
          state.connections.map((c) => (
            <div key={c.installation_id} className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px]">
              <GitHubMark className="size-4 shrink-0" />
              <span className="min-w-0 flex-1">
                Connected to GitHub as <span className="font-medium">{c.account}</span>
                {c.repositories !== null && (
                  <span className="text-muted">
                    {" "}
                    ({c.repositories} {c.repositories === 1 ? "repository" : "repositories"})
                  </span>
                )}
                {c.suspended && <span className="text-danger"> · suspended on GitHub</span>}
              </span>
              {c.manage_url && (
                <a href={c.manage_url} target="_blank" rel="noreferrer" className="flex items-center gap-1 text-[12px] text-muted transition-colors hover:text-fg">
                  Manage on GitHub <ArrowUpRight className="size-3.5" strokeWidth={1.5} />
                </a>
              )}
            </div>
          ))
        ) : state.pending.length > 0 ? (
          <GithubPick owner={owner} pending={state.pending} onDone={reload} />
        ) : (
          <div className="flex flex-wrap items-center gap-3">
            <p className="min-w-0 flex-1 text-[12.5px] leading-relaxed text-muted">
              {state.can_manage
                ? `Install roll's GitHub App for ${owner} once: everyone here, teammates and bots, imports from it. Everyone who can write here can then import any repository it reaches, private ones included. ${SELECTED}`
                : `${owner} isn't connected to GitHub yet. Its admins install roll's GitHub App here.`}
              {waiting.length > 0 && <span className="text-fg"> {waiting.join(", ")} {waiting.length === 1 ? "is" : "are"} waiting for it.</span>}
            </p>
            {state.can_manage && (
              <button type="button" onClick={connect} disabled={leaving || !state.connect} className={primary}>
                {leaving ? <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> : <GitHubMark className="size-3.5" />}
                {leaving ? "Opening GitHub…" : "Install roll's GitHub App"}
              </button>
            )}
          </div>
        )}
        {state.connections.length > 0 && (
          <p className="text-[11.5px] leading-relaxed text-subtle">
            {REACH} {state.can_manage && SELECTED}
          </p>
        )}
        {state.can_manage && state.connections.length > 0 && (
          <button type="button" onClick={connect} disabled={leaving || !state.connect} className={btn}>
            <GitHubMark className="size-3.5" /> Connect another GitHub account
          </button>
        )}
        {state.can_manage && !state.connect && state.connections.length === 0 && (
          <p className="text-[11.5px] text-subtle">This roll's operator connects GitHub for {owner}.</p>
        )}
        {problem && (
          <p role="alert" className="text-[11.5px] text-danger">
            {problem}
          </p>
        )}
      </div>
    </Panel>
  );
}
