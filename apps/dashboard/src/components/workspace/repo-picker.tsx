import { ArrowLeft, Check, ChevronRight, ExternalLink, Link2, Lock, Plus, Search } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { walkArrows } from "@/components/menu-keys";
import { codeApi, validOwnerName, validRepoName, type GithubRepo, type HostConnection, type HostKind, type Owner, type Repo } from "@/lib/code-api";
import { connectionName, HOST_ORDER, HOSTS, hostName, remoteHost } from "@/lib/hosts";
import { pickKey, type RepoPick } from "@/lib/project-repos";
import { useSiteHost } from "@/lib/site";
import { resourceKey } from "@/lib/workspace-resources";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { addOrg, orgsState, scopedOrg } from "@/lib/org-scope";
import { isAdmin } from "@/lib/queue";
import { useWorkspace } from "@/lib/workspace-store";
import { shownOwner } from "../agents/use-connection";
import { GitHubMark } from "../code/shared";
import { GitRemoteForm, HostCredentials, HostRepoList, useConnections, useHostKinds } from "../code/connect-host";
import { HostIcon, RepoMark } from "../code/host-mark";
import { NameHint, useOwnerName } from "../code/names";
import { Skeleton } from "../loading";

/** A step of connecting a repository from another host (`ConnectFlow`). */
type Flow =
  /** A new connection to a host that takes a token. */
  | { at: "host"; kind: Exclude<HostKind, "github" | "git"> }
  /** Where to connect from: GitHub, the owner's connections, every other host, any git remote. */
  | { at: "hosts" }
  /** One connection's repositories. */
  | { at: "repos"; connection: HostConnection }
  /** A plain git remote by its URL. */
  | { at: "git" };

/** A GitHub repository as the picker lists it, whoever's access found it. */
type Listed = GithubRepo & { /** The person can't push to it on GitHub, so roll can't mirror it. */ readOnly?: boolean };

/**
 * Where GitHub's repositories come from. A person lists through their own GitHub authorization
 * (#1584: `github/people.rs`), connected once per roll owner; the operator, who has no account of
 * their own, lists what the App's installations hold.
 */
type Hub =
  | { at: "loading" }
  /** Not set up on this roll, or nothing this caller may list. */
  | { at: "none"; setUp: boolean }
  /** People connect their own GitHub here, and this owner hasn't yet. */
  | { at: "disconnected" }
  | { at: "listed"; login: string | null; accounts: { id: number; account: string; repos: Listed[] }[]; installUrl: string | null; truncated: boolean };

const GITHUB_ERRORS: Record<string, string> = {
  denied: "GitHub wasn't connected: the authorization was declined.",
  state: "That GitHub sign-in had expired. Connect again.",
};

/** What the last trip to GitHub came back with, when it failed (`?github=error&reason=…`). */
function githubProblem(): string | null {
  if (typeof window === "undefined") return null;
  const q = new URLSearchParams(window.location.search);
  return q.get("github") === "error" ? (GITHUB_ERRORS[q.get("reason") ?? ""] ?? "Connecting GitHub didn't finish. Try again.") : null;
}

function useGithub(owner: string, q: string): { hub: Hub; reload: () => void } {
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
      const me = app.user_auth && owner ? await codeApi.githubMe(owner).catch(() => null) : null;
      if (!live) return;
      if (me?.connected) return setLogin(me.login);
      setLogin(null);
      // Every installation's repositories: the operator's to list (403 for anyone else).
      const installs = await codeApi.installations().catch(() => null);
      if (!live) return;
      if (installs) setHub({ at: "listed", login: null, accounts: installs.map((i) => ({ id: i.id, account: i.account, repos: i.repos })), installUrl: app.install_url, truncated: false });
      else setHub(me?.enabled ? { at: "disconnected" } : { at: "none", setUp: true });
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
            setHub({ at: "listed", login, accounts, installUrl: list.install_url, truncated: list.truncated });
          },
          // Expired, or revoked on GitHub's side: connect again.
          () => live && (setLogin(null), setHub({ at: "disconnected" })),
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

/** roll code's own repositories (`null` while asking). */
function useRollRepos(): { repos: Repo[] | null; error: string | null } {
  const [s, setS] = useState<{ repos: Repo[] | null; error: string | null }>({ repos: null, error: null });
  useEffect(() => {
    let live = true;
    codeApi.repos().then(
      (repos) => live && setS({ repos, error: null }),
      (e) => live && setS({ repos: [], error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, []);
  return s;
}

/**
 * One searchable list of every repository a project could take (Vercel's import list, in the
 * Add menu's rows): those on roll that are in no project, those on GitHub (the person's own
 * connection; "Connect GitHub" until there is one), "Connect a repository" from every other host
 * (the owner's connections, a new one, any git remote), and a new one named after what was typed.
 * Connecting a host happens here, in the list's own box; picking a repository tells the caller,
 * which makes it.
 */
export function RepoPicker({
  owner,
  suggest,
  taken,
  returnTo,
  onLeave,
  onPick,
  autoFocus = false,
  className = "",
  flowClassName,
}: {
  /** The roll owner whose GitHub connection lists repositories ("" while there's none yet). */
  owner: string;
  /** What a new repository would be called when nothing is typed (the project's name). */
  suggest: string;
  /** Picks already made (`pickKey`): shown ticked, not offered twice. */
  taken?: ReadonlySet<string>;
  /** The dashboard path GitHub comes back to after "Connect GitHub" (one that opens this list again). */
  returnTo: string;
  /** Just before the page leaves for GitHub: what the caller wants to find again when it's back. */
  onLeave?: () => void;
  onPick: (p: RepoPick) => void;
  autoFocus?: boolean;
  /** The list's own box (its height: it scrolls inside). */
  className?: string;
  /** The box while a host is being connected (a form wants more room than the list); `className` otherwise. */
  flowClassName?: string;
}) {
  const ws = useWorkspace();
  const [q, setQ] = useState("");
  const { repos, error } = useRollRepos();
  const { hub, reload } = useGithub(owner, q);
  const [connecting, setConnecting] = useState(false);
  const [problem, setProblem] = useState<string | null>(githubProblem);
  // Connecting a repository from another host, in the list's own box.
  const [hosts, setHosts] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (autoFocus && !hosts) requestAnimationFrame(() => input.current?.focus());
  }, [autoFocus, hosts]);
  // Back from connecting GitHub: its answer has been read (`problem`), so the address is tidied.
  useEffect(() => {
    const url = new URL(window.location.href);
    if (!url.searchParams.has("github")) return;
    url.searchParams.delete("github");
    url.searchParams.delete("reason");
    window.history.replaceState(window.history.state, "", url);
  }, []);
  // Back from giving roll's App access on GitHub (another tab): what it can see has changed.
  useEffect(() => {
    const on = () => document.visibilityState === "visible" && reload();
    document.addEventListener("visibilitychange", on);
    return () => document.removeEventListener("visibilitychange", on);
  }, [reload]);

  const connect = () => {
    setConnecting(true);
    setProblem(null);
    codeApi.githubAuthorize(owner, returnTo).then(
      ({ url }) => {
        onLeave?.();
        window.location.assign(url);
      },
      (e) => {
        setConnecting(false);
        setProblem(e instanceof Error ? e.message : String(e));
      },
    );
  };

  const needle = q.trim().toLowerCase();
  const match = (s: string) => s.toLowerCase().includes(needle);
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const loose = (repos ?? []).filter((r) => !placed.has(resourceKey({ kind: "repo", ref: r.full_name })) && match(r.full_name));
  // A GitHub repository roll already mirrors is that roll repository: listed once, under "On roll".
  const accounts = hub.at === "listed" ? hub.accounts.map((a) => ({ ...a, repos: a.repos.filter((r) => !r.connected_repo && match(r.full_name)) })).filter((a) => a.repos.length) : [];
  const fresh = (needle ? q.trim() : suggest).replace(/\s+/g, "-");
  const canMake = validRepoName(fresh);
  const seesNothing = hub.at === "listed" && !needle && !hub.accounts.some((a) => a.repos.length);
  const firstGithub = accounts.flatMap((a) => a.repos.filter((r) => !r.readOnly).map((r): RepoPick => ({ type: "github", installation: a.id, repo: r })))[0];
  const first: RepoPick | null = loose[0] ? { type: "existing", repo: loose[0] } : (firstGithub ?? (canMake ? { type: "new", name: fresh, visibility: "private" } : null));
  const has = (p: RepoPick) => taken?.has(pickKey(p)) ?? false;

  if (hosts)
    return (
      <ConnectFlow
        owner={owner}
        className={flowClassName ?? className}
        onExit={() => setHosts(false)}
        onPick={onPick}
        github={
          <>
            <Row
              mark={<RepoMark host="github" />}
              title={connecting ? "Opening GitHub…" : "GitHub"}
              sub={
                hub.at === "listed"
                  ? `Connected${hub.login ? ` as ${hub.login}` : ""}: its repositories are in the list`
                  : hub.at === "disconnected"
                    ? owner
                      ? "Through roll's GitHub App: pick from the repositories you can push to"
                      : "Start a repository on roll first: it gives you a name here"
                    : hub.at === "loading"
                      ? "Asking GitHub…"
                      : hub.setUp
                        ? "Nothing on GitHub for you to list here"
                        : "Not set up on this roll yet: its operator adds roll's GitHub App"
              }
              disabled={hub.at === "loading" || hub.at === "none" || connecting || (hub.at === "disconnected" && !owner)}
              done={false}
              onClick={() => (hub.at === "listed" ? setHosts(false) : connect())}
            />
            {problem && <p className="px-2 py-2 text-[11.5px] text-danger">{problem}</p>}
          </>
        }
      />
    );

  return (
    <div className={`flex min-h-0 flex-col ${className}`} onKeyDown={walkArrows}>
      <div className="flex shrink-0 items-center gap-2 border-b border-line px-3 py-2.5 text-subtle">
        <Search className="size-3.5 shrink-0" />
        <input
          ref={input}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            // Enter picks the first row, never submits a form the list sits in.
            e.preventDefault();
            if (first && !has(first)) onPick(first);
          }}
          placeholder="Search repositories, or name a new one…"
          aria-label="Search repositories"
          spellCheck={false}
          autoComplete="off"
          className="min-w-0 flex-1 bg-transparent text-[12.5px] text-fg outline-none placeholder:text-subtle"
        />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-1 [scrollbar-width:none]">
        {loose.length > 0 && <Group>On roll</Group>}
        {loose.map((r) => {
          const pick: RepoPick = { type: "existing", repo: r };
          return (
            <Row
              key={r.id}
              mark={<RepoMark host={r.source} />}
              title={r.full_name}
              sub={`${r.default_branch} · ${r.source === "native" ? r.visibility : `mirrors ${r.remote ? remoteHost(r.remote) : hostName(r.source)}`}`}
              done={has(pick)}
              onClick={() => onPick(pick)}
            />
          );
        })}

        {accounts.map((a) => (
          <div key={a.id}>
            <Group>GitHub · {a.account}</Group>
            {a.repos.map((r) => {
              const pick: RepoPick = { type: "github", installation: a.id, repo: r };
              return (
                <Row
                  key={r.full_name}
                  mark={<RepoMark host="github" />}
                  title={r.full_name}
                  locked={r.private}
                  sub={r.readOnly ? "Read only for you on GitHub, so roll can't mirror it" : r.default_branch}
                  disabled={r.readOnly}
                  done={has(pick)}
                  onClick={() => onPick(pick)}
                />
              );
            })}
          </div>
        ))}
        {hub.at === "loading" && (
          <div aria-hidden className="skeleton-in px-2 py-2">
            {[62, 44].map((w) => (
              <div key={w} className="flex items-center gap-2.5 py-1.5">
                <Skeleton className="size-6 shrink-0 rounded-md" />
                <Skeleton className="h-2.5" style={{ width: `${w}%` }} />
              </div>
            ))}
          </div>
        )}

        {canMake && (
          <>
            <Group>New</Group>
            <Row
              mark={
                <span className="grid size-6 shrink-0 place-items-center rounded-md border border-dashed border-line-3 text-muted">
                  <Plus className="size-3.5" />
                </span>
              }
              title={
                <>
                  Create <span className="font-mono text-[12px]">{fresh}</span>
                </>
              }
              sub="An empty repository on roll"
              done={has({ type: "new", name: fresh, visibility: "private" })}
              onClick={() => onPick({ type: "new", name: fresh, visibility: "private" })}
            />
          </>
        )}

        {needle && !loose.length && !accounts.length && !canMake && <p className="px-2 py-3 text-[12px] text-subtle">Nothing matches, and that isn&apos;t a name a repository can have.</p>}
        {(problem || error) && <p className="px-2 py-2 text-[11.5px] text-danger">{problem ?? error}</p>}
      </div>
      {/* Every other way in, always in reach however long the list: GitHub, the owner's connections, other hosts, any git remote. */}
      <button
        type="button"
        onClick={() => setHosts(true)}
        className="flex shrink-0 items-center gap-2.5 border-t border-line px-3 py-2 text-left transition-colors hover:bg-fg/[0.04] focus-visible:bg-fg/[0.06]"
      >
        <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight">
          <Link2 className="size-3.5" strokeWidth={1.5} />
        </span>
        <span className="min-w-0 flex-1 leading-tight">
          <span className="block text-[12.5px] font-medium">Connect a repository</span>
          <span className="block truncate text-[11px] text-subtle">GitHub, GitLab, Bitbucket, Gitea, Forgejo, Azure DevOps or any git remote</span>
        </span>
        <ChevronRight className="size-3.5 shrink-0 text-subtle" />
      </button>
      {/* Where more would come from, said once at the foot: GitHub not set up here, or roll's App sees too little. */}
      {hub.at === "listed" && (
        <div className="flex shrink-0 items-center gap-2 border-t border-line px-3 py-2 text-[11px] text-subtle">
          <GitHubMark className="size-3.5 shrink-0" />
          <span className="min-w-0 flex-1 truncate">
            {seesNothing ? "roll can't see any repository yet." : hub.truncated ? "More than fit here: search for it." : hub.login ? `Connected as ${hub.login}` : "Not listed?"}
          </span>
          {hub.installUrl && (
            <a href={hub.installUrl} target="_blank" rel="noreferrer" className="flex shrink-0 items-center gap-1 text-muted transition-colors hover:text-fg">
              {seesNothing ? "Install roll on GitHub" : "Give roll access on GitHub"} <ExternalLink className="size-3.5" />
            </a>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * Connecting a repository from a host other than roll: `github` first when the caller lists GitHub
 * (the Add menus do; the agents' Add a project lists GitHub itself), then `owner`'s connections,
 * every other host this server connects to (a new connection, its token checked with the host),
 * then any git remote. Picking a repository tells the caller, which makes it. Back from the list of
 * hosts is `onExit`.
 */
export function ConnectFlow({
  owner,
  onPick,
  onExit,
  github,
  className = "",
}: {
  owner: string;
  onPick: (p: RepoPick) => void;
  onExit: () => void;
  /** GitHub's row (and why it can't be used, if it can't), when the caller offers it here. */
  github?: ReactNode;
  className?: string;
}) {
  const kinds = useHostKinds();
  const { connections, reload } = useConnections(owner);
  const [flow, setFlow] = useState<Flow>({ at: "hosts" });
  // Every host this server connects to but GitHub (through its App) and a plain remote (last).
  const tokenHosts = HOST_ORDER.filter((k): k is Exclude<HostKind, "github" | "git"> => k !== "github" && k !== "git" && !!kinds?.some((h) => h.kind === k && h.available));
  const gitRemote = !!kinds?.some((h) => h.kind === "git" && h.available);
  const mine = (connections ?? []).filter((c) => tokenHosts.includes(c.kind as never));
  const back = () => {
    if (flow.at === "hosts") return onExit();
    setFlow({ at: "hosts" });
    reload();
  };
  const kind = flow.at === "host" ? flow.kind : flow.at === "repos" ? flow.connection.kind : flow.at === "git" ? "git" : null;
  return (
    <div className={`flex min-h-0 flex-col ${className}`} onKeyDown={(e) => e.key === "Escape" && (e.stopPropagation(), back())}>
      <div className="flex shrink-0 items-center gap-2 border-b border-line px-2 py-2">
        <button type="button" onClick={back} aria-label="Back" className="grid size-6 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
          <ArrowLeft className="size-3.5" />
        </button>
        {kind && <HostIcon kind={kind} className="size-3.5 shrink-0 text-muted" />}
        <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">
          {flow.at === "hosts" ? "Connect a repository" : flow.at === "host" ? `Connect ${HOSTS[flow.kind].name}` : flow.at === "repos" ? connectionName(flow.connection) : "Any git remote"}
        </span>
      </div>
      {flow.at === "hosts" ? (
        <div className="rise min-h-0 flex-1 overflow-y-auto p-1 [scrollbar-width:none]" onKeyDown={walkArrows}>
          {github}
          {mine.length > 0 && <Group>{owner}&apos;s connections</Group>}
          {mine.map((c) => (
            <Row
              key={c.id}
              mark={<RepoMark host={c.kind} />}
              title={connectionName(c)}
              sub={c.refused_at ? "The host refused its token: replace it on the owner's page" : `Pick a repository${c.repos.length ? ` · ${c.repos.length} connected` : ""}`}
              done={false}
              onClick={() => setFlow({ at: "repos", connection: c })}
            />
          ))}
          {tokenHosts.length > 0 && <Group>{mine.length ? "Another host" : "Other hosts"}</Group>}
          {tokenHosts.map((k) => (
            <Row
              key={k}
              mark={<RepoMark host={k} />}
              title={HOSTS[k].name}
              sub={!owner ? "Start a repository on roll first: it gives you a name here" : mine.some((c) => c.kind === k) ? "Another connection, with another token" : HOSTS[k].blurb}
              disabled={!owner}
              done={false}
              onClick={() => setFlow({ at: "host", kind: k })}
            />
          ))}
          {gitRemote && (
            <>
              <Group>Anything else</Group>
              <Row mark={<RepoMark host="git" />} title="Any git remote" sub="By its HTTPS URL: history in, landings pushed back" done={false} onClick={() => setFlow({ at: "git" })} />
            </>
          )}
        </div>
      ) : flow.at === "repos" ? (
        <HostRepoList
          key={flow.connection.id}
          owner={owner}
          connection={flow.connection}
          className="min-h-0 flex-1"
          onPick={(repo) => onPick({ type: "host", owner, connection: flow.connection, repo })}
        />
      ) : (
        <div className="rise min-h-0 flex-1 overflow-y-auto p-3 [scrollbar-width:none]">
          {flow.at === "host" ? (
            <HostCredentials key={flow.kind} owner={owner} kind={flow.kind} onConnected={(connection) => setFlow({ at: "repos", connection })} />
          ) : (
            <GitRemoteForm onSubmit={(login) => onPick({ type: "git", ...login })} />
          )}
        </div>
      )}
    </div>
  );
}

const Group = ({ children }: { children: ReactNode }) => <div className="px-2 pt-2 pb-1 text-[10.5px] font-medium text-subtle first:pt-1">{children}</div>;

function Row({ mark, title, sub, locked, disabled, done, onClick }: { mark: ReactNode; title: ReactNode; sub: string; locked?: boolean; disabled?: boolean; done: boolean; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={done || disabled}
      className="flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07] disabled:hover:bg-transparent"
    >
      {mark}
      <span className={`min-w-0 flex-1 leading-tight ${done || disabled ? "opacity-60" : ""}`}>
        <span className="flex items-center gap-1.5 text-[12.5px] font-medium">
          <span className="truncate">{title}</span>
          {locked && <Lock className="size-3.5 shrink-0 text-subtle" aria-label="private" />}
        </span>
        <span className="block truncate text-[11px] text-subtle">{sub}</span>
      </span>
      {done && <Check className="size-3.5 shrink-0 text-accent" aria-label="Added" />}
    </button>
  );
}

/**
 * Who a new repository is made under: one of the owners the caller can make repositories for (the
 * one the dashboard shows first), a new organisation, or, with no owner yet, the name they claim
 * on roll. A name that's typed is only made by `ensure`, when the repository is.
 */
/** `inProject`: the project's owner (`usr_…`, `org_…`): an org's project makes its repos under
 * the org when the person manages it. */
export function useRepoOwner(inProject?: string) {
  const [owners, setOwners] = useState<Owner[] | null>(null);
  const [owner, setOwner] = useState("");
  // A new organisation instead of one of `owners`.
  const [org, setOrg] = useState(false);
  const [typed, setTyped] = useState("");
  useEffect(() => {
    let live = true;
    Promise.all([codeApi.owners().catch(() => [] as Owner[]), shownOwner(), codeApi.info().catch(() => null), orgsApi.list().catch(() => [] as Org[])]).then(([all, shown, info, orgs]) => {
      if (!live) return;
      // Someone makes repositories under their own name and the orgs they own or administer
      // (docs/orgs.md); an admin under anyone.
      const managed = new Set(orgs.filter((o) => managesOrg(o.role)).map((o) => o.name));
      const list = isAdmin(info) ? all : all.filter((o) => o.name === shown || managed.has(o.name));
      setOwners(list);
      const scoped = scopedOrg(orgsState());
      const projects = orgs.find((o) => o.id === inProject && managed.has(o.name));
      const want = projects?.name ?? (scoped && managed.has(scoped.name) ? scoped.name : shown);
      setOwner((list.find((o) => o.name === want) ?? list.find((o) => o.kind === "user") ?? list[0])?.name ?? "");
    });
    return () => {
      live = false;
    };
  }, []);
  /** Nobody to make it under yet: a name is claimed first. */
  const first = owners?.length === 0;
  const fresh = first || org;
  const status = useOwnerName(fresh ? typed : "");
  return {
    owners,
    owner,
    setOwner,
    org,
    setOrg,
    typed,
    setTyped,
    status,
    first,
    /** A name to make (claimed, or a new organisation's) rather than one that exists. */
    fresh,
    /** The name repositories will sit under, as far as it's known. */
    name: fresh ? (validOwnerName(typed) ? typed : "") : owner,
    ready: owners !== null && (fresh ? validOwnerName(typed) && status.state === "available" : !!owner),
    /** The owner to make repositories under, making the typed one first. */
    async ensure(): Promise<string> {
      if (!fresh) return owner;
      let made: Owner;
      if (first) made = await codeApi.createOwner(typed, "user");
      else {
        // A new org is a real one (docs/orgs.md): its members, its owner (them), its code owner.
        const org = await orgsApi.create(typed);
        addOrg(org);
        made = { ...(await codeApi.owner(org.name)), kind: "org" };
      }
      setOwners((l) => [...(l ?? []), made]);
      setOwner(made.name);
      setOrg(false);
      setTyped("");
      return made.name;
    },
  };
}

export type RepoOwner = ReturnType<typeof useRepoOwner>;

const field = "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none placeholder:text-subtle focus:border-accent/60";
const NEW_ORG = "+new";

/** The owner's control, under the caller's own label: nothing until the owners are known. */
export function OwnerField({ at }: { at: RepoOwner }) {
  const site = useSiteHost();
  if (at.owners === null) return <Skeleton className="h-8 w-full rounded-lg" />;
  return (
    <>
      {!at.first && (
        <select
          value={at.org ? NEW_ORG : at.owner}
          onChange={(e) => {
            const v = e.target.value;
            at.setOrg(v === NEW_ORG);
            if (v !== NEW_ORG) at.setOwner(v);
          }}
          aria-label="Owner"
          className={field}
        >
          {at.owners.map((o) => (
            <option key={o.name} value={o.name}>
              {o.name}
              {o.kind === "org" ? " · organisation" : ""}
            </option>
          ))}
          <option value={NEW_ORG}>New organisation…</option>
        </select>
      )}
      {at.fresh && (
        <>
          <input
            autoFocus={at.org}
            value={at.typed}
            onChange={(e) => at.setTyped(e.target.value.toLowerCase())}
            placeholder={at.first ? "ada" : "acme"}
            spellCheck={false}
            autoComplete="off"
            aria-label={at.first ? "Your name on roll" : "Organisation name"}
            className={`${field} ${at.first ? "" : "mt-1.5"}`}
          />
          <span className="mt-1 block">
            {at.typed ? (
              <NameHint status={at.status} available={`${site}/${at.typed} is yours`} />
            ) : (
              <span className="block h-4 text-[11px] text-subtle">{at.first ? `Your repositories sit under it: ${site}/name.` : `Its repositories sit under it: ${site}/name.`}</span>
            )}
          </span>
        </>
      )}
    </>
  );
}
