import { LoaderCircle, RotateCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { ApiError, codeApi, type GithubRepo } from "@/lib/code-api";
import { githubReturn, leaveFor, tidyGithubReturn, type GithubReturn } from "@/lib/github-trip";
import { GitHubMark } from "../code/shared";

/** A GitHub repository as the picker lists it, whoever's access found it. */
export type Listed = GithubRepo & { /** The person can't push to it on GitHub, so roll can't mirror it. */ readOnly?: boolean };

/**
 * Where GitHub's repositories come from. A person lists through their own GitHub authorization
 * (`github/people.rs`), connected once per roll owner; only when this roll doesn't let people
 * authorize does the operator list what the App's installations hold (admin-only).
 */
export type Hub =
  | { at: "loading" }
  /** Not set up on this roll, or nothing this caller may list. */
  | { at: "none"; setUp: boolean }
  /** People connect their own GitHub here, and this owner hasn't (or its authorization lapsed). */
  | { at: "disconnected"; expired: boolean }
  /** GitHub didn't answer (its rate limit, or down). */
  | { at: "failed"; problem: string }
  | {
      at: "listed";
      /** Connected as (the person's own authorization); null: the operator's listing. */
      login: string | null;
      /** How many installations reach anything for this caller. */
      installations: number;
      accounts: { id: number; account: string; repos: Listed[] }[];
      installUrl: string | null;
      truncated: boolean;
    };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function useGithub(owner: string, q: string): { hub: Hub; reload: () => void } {
  const [hub, setHub] = useState<Hub>({ at: "loading" });
  // Connected as: the person's list is asked again as the search changes (GitHub's side has more than one page).
  const [login, setLogin] = useState<string | null>(null);
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    (async () => {
      const app = await codeApi.github().catch(() => null);
      if (!live) return;
      if (!app?.configured) return setHub({ at: "none", setUp: false });
      if (app.user_auth) {
        // Everyone, the operator too, picks through their own authorization when people can.
        if (!owner) return setHub({ at: "disconnected", expired: false });
        const me = await codeApi.githubMe(owner).then(
          (m) => m,
          (e: unknown) => ({ failed: message(e) }),
        );
        if (!live) return;
        if ("failed" in me) return setHub({ at: "failed", problem: me.failed });
        if (me.connected) return setLogin(me.login);
        setLogin(null);
        return setHub({ at: "disconnected", expired: false });
      }
      setLogin(null);
      // Every installation's repositories: the operator's to list (403 for anyone else).
      const installs = await codeApi.installations().catch(() => null);
      if (!live) return;
      if (!installs) return setHub({ at: "none", setUp: true });
      const accounts = installs.map((i) => ({ id: i.id, account: i.account, repos: i.repos }));
      setHub({ at: "listed", login: null, installations: installs.length, accounts, installUrl: app.install_url, truncated: false });
    })();
    return () => {
      live = false;
    };
  }, [owner, n]);
  useEffect(() => {
    if (!login) return;
    let live = true;
    const t = setTimeout(
      () =>
        codeApi.githubRepos(owner, q.trim() || undefined).then(
          (list) => {
            if (!live) return;
            const accounts = list.installations.map((i) => ({ id: i.id, account: i.account, repos: list.repos.filter((r) => r.installation_id === i.id).map((r): Listed => ({ ...r, readOnly: !r.can_import })) }));
            setHub({ at: "listed", login, installations: list.installations.length, accounts, installUrl: list.install_url, truncated: list.truncated });
          },
          (e: unknown) => {
            if (!live) return;
            // 409: not connected, or GitHub refused the token and its refresh (connect again).
            if (e instanceof ApiError && e.status === 409) {
              setLogin(null);
              const body = e.body as { reconnect?: boolean } | null;
              return setHub({ at: "disconnected", expired: !!body?.reconnect });
            }
            setHub({ at: "failed", problem: message(e) });
          },
        ),
      q ? 250 : 0,
    );
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [owner, login, q, n]);
  return { hub, reload: useCallback(() => setN((n) => n + 1), []) };
}

/**
 * Trips to GitHub from the picker: authorizing ("Continue with GitHub"), installing roll's App or
 * giving it more repositories. Each comes back to `returnTo` (a path that opens the picker again),
 * which reads what it came back with once (`back`).
 */
export function useGithubTrip(owner: string, returnTo: string, onLeave?: () => void) {
  const [back] = useState<GithubReturn | null>(() => (typeof window === "undefined" ? null : githubReturn(window.location.search)));
  const [leaving, setLeaving] = useState(false);
  const [problem, setProblem] = useState<string | null>(back?.outcome === "error" ? back.problem : null);
  useEffect(() => tidyGithubReturn(), []);
  const go = (start: (owner: string, returnTo: string) => Promise<{ url: string }>) => {
    setLeaving(true);
    setProblem(null);
    start(owner, returnTo).then(
      ({ url }) => {
        onLeave?.();
        leaveFor(url);
      },
      (e) => {
        setLeaving(false);
        setProblem(message(e));
      },
    );
  };
  return {
    back,
    leaving,
    problem,
    connect: () => go(codeApi.githubAuthorize),
    install: () => go(codeApi.githubInstall),
  };
}

/**
 * The picker's one GitHub action, first in the list until the person's repositories are in it:
 * Continue with GitHub (authorize, and install when needed: rolld goes straight on), Install on
 * GitHub when it's installed nowhere they reach, or Try again when GitHub didn't answer.
 */
export function GithubLead({
  hub,
  owner,
  leaving,
  problem,
  requested,
  onConnect,
  onInstall,
  onRetry,
}: {
  hub: Hub;
  owner: string;
  leaving: boolean;
  problem: string | null;
  /** An organisation's owners were just asked to approve roll's App. */
  requested: boolean;
  onConnect: () => void;
  onInstall: () => void;
  onRetry: () => void;
}) {
  const lead =
    hub.at === "disconnected"
      ? {
          title: hub.expired ? "Reconnect GitHub" : "Import from GitHub",
          sub: hub.expired
            ? "roll's access to your GitHub lapsed. Continue, and you're back here with your repositories."
            : "Pick from your repositories. roll brings in their history, issues and pull requests, and pushes what lands back to GitHub.",
          act: "Continue with GitHub",
          onClick: onConnect,
          disabled: !owner,
          note: owner ? null : "Make a repository on roll first: it gives you a name to connect GitHub under.",
        }
      : hub.at === "listed" && hub.login && hub.installations === 0
        ? {
            title: requested ? "Waiting for approval" : "Install roll on GitHub",
            sub: requested
              ? "The organisation's owners were asked to approve roll on GitHub. Its repositories show here once they do; or install it on your own account."
              : `Connected as ${hub.login}. Choose the repositories roll can reach, and GitHub brings you back here.`,
            act: "Install on GitHub",
            onClick: onInstall,
            disabled: false,
            note: null,
          }
        : hub.at === "failed"
          ? { title: "GitHub didn't answer", sub: hub.problem, act: "Try again", onClick: onRetry, disabled: false, note: null }
          : null;
  if (!lead) return null;
  const retry = hub.at === "failed";
  return (
    <section aria-label="GitHub" className="rise m-1 mb-2 rounded-xl border border-line-2 bg-raised p-3 inset-shadow-highlight">
      <div className="flex items-start gap-2.5">
        <span className="grid size-8 shrink-0 place-items-center rounded-lg border border-line-2 bg-canvas">
          <GitHubMark className="size-4" />
        </span>
        <div className="min-w-0 flex-1 leading-tight">
          <p className="text-[12.5px] font-medium">{lead.title}</p>
          <p className="mt-1 text-[11.5px] leading-relaxed text-subtle">{lead.sub}</p>
        </div>
      </div>
      <button
        type="button"
        onClick={lead.onClick}
        disabled={lead.disabled || leaving}
        className={`mt-3 flex h-8 w-full items-center justify-center gap-2 rounded-lg text-[12.5px] font-medium transition-opacity duration-150 disabled:opacity-50 ${
          retry ? "border border-line-2 bg-canvas text-fg hover:bg-fg/[0.06]" : "bg-fg text-bg hover:opacity-90"
        }`}
      >
        {leaving ? (
          <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" />
        ) : retry ? (
          <RotateCw className="size-3.5" strokeWidth={1.5} />
        ) : (
          <GitHubMark className="size-3.5" />
        )}
        {leaving ? "Opening GitHub…" : lead.act}
      </button>
      {lead.note && <p className="mt-2 text-[11px] text-subtle">{lead.note}</p>}
      {problem && (
        <p role="alert" className="mt-2 text-[11.5px] text-danger">
          {problem}
        </p>
      )}
    </section>
  );
}
