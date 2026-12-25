import { LoaderCircle, RotateCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { ApiError, codeApi, type GithubRepo, type GithubRepoList, type OwnerGithub } from "@/lib/code-api";
import { githubReturn, leaveFor, tidyGithubReturn, type GithubReturn } from "@/lib/github-trip";
import { momentMs } from "@/lib/time";
import { GitHubMark } from "../code/shared";

/** A GitHub repository as the picker lists it, whoever's access found it. */
export type Listed = GithubRepo & { /** The person can't push to it on GitHub, so roll can't mirror it. */ readOnly?: boolean; /** Unix seconds of the last push, where the listing says. */ pushed_at?: number | null };

/**
 * Where GitHub's repositories come from. The owner's one GitHub connection (an installation of
 * roll's App bound to it, `github/bindings.rs`) serves everyone in it; without one, someone who
 * manages the owner connects it. A person's own authorization (`github/people.rs`) is only the
 * fallback for an owner with no connection; when this roll doesn't let people authorize, the
 * operator lists what the App's installations hold (admin-only).
 */
export type Hub =
  | { at: "loading" }
  /** Not set up on this roll, or nothing this caller may list. */
  | { at: "none"; setUp: boolean }
  /**
   * Not connected. `bind`: the owner's connection is what's missing (its managers connect it;
   * `canManage` false: ask one of them); otherwise the person's own authorization lapsed.
   */
  | { at: "disconnected"; expired: boolean; bind?: boolean; canManage?: boolean }
  /** Connecting the owner's GitHub found several installations: one is picked. */
  | { at: "pick"; pending: OwnerGithub["pending"] }
  /** GitHub didn't answer (its rate limit, or down). */
  /** `refusedSince`: GitHub refuses to renew the person's sign-in, for a day or more. */
  | { at: "failed"; problem: string; refusedSince?: number | null }
  | {
      at: "listed";
      /** Connected as: the owner's connection's account(s), or the person's own login; null: the operator's listing. */
      login: string | null;
      /** The owner's connection's page on GitHub (what it reaches is changed there); null: the person's own. */
      manageUrl?: string | null;
      /** How many installations reach anything for this caller. */
      installations: number;
      accounts: { id: number; account: string; repos: Listed[] }[];
      installUrl: string | null;
      truncated: boolean;
    };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function useGithub(owner: string, q: string): { hub: Hub; reload: () => void } {
  const [hub, setHub] = useState<Hub>({ at: "loading" });
  // Whose list is asked again as the search changes: the owner's connection, or the person's own.
  const [source, setSource] = useState<{ kind: "owner" | "person"; login: string; manageUrl: string | null; refusedSince?: number | null } | null>(null);
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    (async () => {
      const app = await codeApi.github().catch(() => null);
      if (!live) return;
      if (!app?.configured) return setHub({ at: "none", setUp: false });
      setSource(null);
      // The owner's one connection first: it serves everyone in the owner.
      const own = owner ? await codeApi.ownerGithub(owner).catch(() => null) : null;
      if (!live) return;
      if (own && own.connections.length > 0) {
        return setSource({ kind: "owner", login: own.connections.map((c) => c.account).join(", "), manageUrl: own.connections[0]?.manage_url ?? null });
      }
      if (own && own.pending.length > 0) return setHub({ at: "pick", pending: own.pending });
      if (app.user_auth) {
        if (!owner) return setHub({ at: "disconnected", expired: false });
        // The fallback: a person who connected their own GitHub before owners had one.
        const me = own && !own.can_manage ? null : await codeApi.githubMe(owner).catch((e: unknown) => (own ? null : { failed: message(e) }));
        if (!live) return;
        if (me && "failed" in me) return setHub({ at: "failed", problem: me.failed });
        if (me?.connected) return setSource({ kind: "person", login: me.login, manageUrl: null, refusedSince: me.refused_since });
        return setHub({ at: "disconnected", expired: false, bind: !!own?.connect, canManage: own ? own.can_manage : true });
      }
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
    if (!source) return;
    let live = true;
    const list: (owner: string, q?: string) => Promise<GithubRepoList> = source.kind === "owner" ? codeApi.ownerGithubRepos : codeApi.githubRepos;
    const t = setTimeout(
      () =>
        list(owner, q.trim() || undefined).then(
          (list) => {
            if (!live) return;
            const accounts = list.installations.map((i) => ({ id: i.id, account: i.account, repos: list.repos.filter((r) => r.installation_id === i.id).map((r): Listed => ({ ...r, readOnly: !r.can_import })) }));
            setHub({ at: "listed", login: source.login, manageUrl: source.manageUrl, installations: list.installations.length, accounts, installUrl: list.install_url, truncated: list.truncated });
          },
          (e: unknown) => {
            if (!live) return;
            // 409 (the person's own): not connected, or GitHub refused the token and its refresh.
            if (source.kind === "person" && e instanceof ApiError && e.status === 409) {
              setSource(null);
              const body = e.body as { reconnect?: boolean } | null;
              return setHub({ at: "disconnected", expired: !!body?.reconnect });
            }
            setHub({ at: "failed", problem: message(e), refusedSince: source.refusedSince });
          },
        ),
      q ? 250 : 0,
    );
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [owner, source, q, n]);
  return { hub, reload: useCallback(() => setN((n) => n + 1), []) };
}

/**
 * Trips to GitHub from the picker: connecting the owner's GitHub (or, the fallback, the person's
 * own: "Continue with GitHub"), installing roll's App or giving it more repositories (the owner's
 * connection's own page on GitHub). Each comes back to `returnTo` (a path that opens the picker
 * again), which reads what it came back with once (`back`).
 */
export function useGithubTrip(owner: string, returnTo: string, onLeave?: () => void, hub?: Hub) {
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
    connect: () => go(hub?.at === "disconnected" && hub.bind ? (o, r) => codeApi.ownerGithubConnect(o, r) : codeApi.githubAuthorize),
    install: () => {
      const manage = hub?.at === "listed" ? hub.manageUrl : null;
      if (manage) return leaveFor(manage);
      go(codeApi.githubInstall);
    },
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
  if (hub.at === "pick") return <GithubPick owner={owner} pending={hub.pending} onDone={onRetry} />;
  const lead =
    hub.at === "disconnected" && hub.bind
      ? {
          title: "Connect GitHub",
          sub: `Once for ${owner}: teammates and bots import from it too.`,
          act: "Install roll's GitHub App",
          onClick: onConnect,
          disabled: !owner || hub.canManage === false,
          note: hub.canManage === false ? `Only ${owner}'s admins connect its GitHub: ask one of them.` : null,
        }
      : hub.at === "disconnected"
      ? {
          title: hub.expired ? "Reconnect GitHub" : "Import from GitHub",
          sub: hub.expired
            ? "roll's access to your GitHub lapsed."
            : "With its history, issues and pull requests.",
          act: "Continue with GitHub",
          onClick: onConnect,
          disabled: !owner,
          note: owner ? null : "Make a repository on roll first: it gives you a name to connect GitHub under.",
        }
      : hub.at === "listed" && hub.login && hub.installations === 0
        ? {
            title: requested ? "Waiting for approval" : "Install roll on GitHub",
            sub: requested
              ? "Its repositories show here once the organisation's owners approve roll. Or install it on your own account."
              : `Connected as ${hub.login}. Choose which repositories roll can reach.`,
            act: "Install on GitHub",
            onClick: onInstall,
            disabled: false,
            note: null,
          }
        : hub.at === "failed"
          ? hub.refusedSince
            ? { title: "Connect GitHub again", sub: `GitHub hasn't accepted roll's sign-in since ${momentMs(hub.refusedSince * 1000)}. Connect again if it stays like this.`, act: "Continue with GitHub", onClick: onConnect, disabled: false, note: null }
            : { title: "GitHub didn't answer", sub: hub.problem, act: "Try again", onClick: onRetry, disabled: false, note: null }
          : null;
  if (!lead) return null;
  const retry = hub.at === "failed" && !hub.refusedSince;
  return (
    <section aria-label="GitHub" className="rise @container mx-1.5 mt-1 mb-2 rounded-xl border border-line-2 bg-raised p-3 inset-shadow-highlight">
      <div className="flex items-center gap-3 @max-[24rem]:flex-wrap">
        <GitHubMark className="size-5 shrink-0" />
        <div className="min-w-0 flex-1 leading-tight">
          <p className="text-[13px] font-medium">{lead.title}</p>
          <p className="mt-0.5 text-[12px] leading-snug text-pretty text-muted">{lead.sub}</p>
        </div>
        <button
          type="button"
          onClick={lead.onClick}
          disabled={lead.disabled || leaving}
          className={`flex h-8 shrink-0 items-center justify-center gap-1.5 rounded-lg px-3 text-[12.5px] font-medium transition-opacity duration-150 disabled:opacity-50 @max-[24rem]:w-full ${
            retry ? "border border-line-2 bg-canvas text-fg hover:bg-fg/[0.06]" : "bg-fg text-bg hover:opacity-90"
          }`}
        >
          {leaving ? <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> : retry ? <RotateCw className="size-3.5" strokeWidth={1.5} /> : null}
          {leaving ? "Opening GitHub…" : lead.act}
        </button>
      </div>
      {lead.note && <p className="mt-2 text-[12px] text-subtle">{lead.note}</p>}
      {problem && (
        <p role="alert" className="mt-2 text-[12px] text-danger">
          {problem}
        </p>
      )}
    </section>
  );
}

/** Connecting found several GitHub accounts the person administers: they pick the one for `owner`. */
export function GithubPick({ owner, pending, onDone }: { owner: string; pending: OwnerGithub["pending"]; onDone: () => void }) {
  const [busy, setBusy] = useState<number | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const bind = (id: number) => {
    setBusy(id);
    setProblem(null);
    codeApi.ownerGithubBind(owner, id).then(onDone, (e: unknown) => {
      setBusy(null);
      setProblem(message(e));
    });
  };
  return (
    <section aria-label="GitHub" className="rise mx-1.5 mt-1 mb-2 rounded-xl border border-line-2 bg-raised p-3 inset-shadow-highlight">
      <p className="text-[12.5px] font-medium">Which GitHub account is {owner}'s?</p>
      <p className="mt-1 text-[11.5px] leading-relaxed text-subtle">Everyone in {owner} imports from the one you pick.</p>
      <div className="mt-2 flex flex-col gap-1">
        {pending.map((p) => (
          <button
            key={p.installation_id}
            type="button"
            onClick={() => bind(p.installation_id)}
            disabled={busy !== null}
            className="flex h-8 items-center gap-2 rounded-lg border border-line-2 bg-canvas px-2.5 text-[12.5px] transition-colors duration-150 hover:bg-fg/[0.06] disabled:opacity-50"
          >
            {busy === p.installation_id ? <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> : <GitHubMark className="size-3.5" />}
            <span className="min-w-0 flex-1 truncate text-left">{p.account}</span>
            <span className="text-[11px] text-subtle">{p.account_type === "Organization" ? "organisation" : "account"}</span>
          </button>
        ))}
      </div>
      {problem && (
        <p role="alert" className="mt-2 text-[11.5px] text-danger">
          {problem}
        </p>
      )}
    </section>
  );
}
