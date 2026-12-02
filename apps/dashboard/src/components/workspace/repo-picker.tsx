import { HorizonMark } from "@roll/brand";
import { Check, ExternalLink, Lock, Plus, Search } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { walkArrows } from "@/components/ui";
import { codeApi, validOwnerName, validRepoName, type GithubRepo, type Owner, type Repo } from "@/lib/code-api";
import { pickKey, type RepoPick } from "@/lib/project-repos";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { shownOwner } from "../agents/use-connection";
import { GitHubMark } from "../code/shared";
import { NameHint, useOwnerName } from "../code/names";
import { Skeleton } from "../loading";

/** Where a repository is from, on the same raised tile as every kind on the canvas. */
export function RepoMark({ github, size = 24 }: { github: boolean; size?: number }) {
  return (
    <span className="grid shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight" style={{ width: size, height: size }}>
      {github ? <GitHubMark className="size-3.5" /> : <HorizonMark size={Math.round(size * 0.58)} interactive={false} />}
    </span>
  );
}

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
 * connection; "Connect GitHub" until there is one), and a new one named after what was typed.
 * Picking tells the caller; it makes nothing itself.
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
}) {
  const ws = useWorkspace();
  const [q, setQ] = useState("");
  const { repos, error } = useRollRepos();
  const { hub, reload } = useGithub(owner, q);
  const [connecting, setConnecting] = useState(false);
  const [problem, setProblem] = useState<string | null>(githubProblem);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (autoFocus) requestAnimationFrame(() => input.current?.focus());
  }, [autoFocus]);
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
              mark={<RepoMark github={r.source === "github"} />}
              title={r.full_name}
              sub={`${r.default_branch} · ${r.source === "github" ? "mirrors GitHub" : r.visibility}`}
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
                  mark={<RepoMark github />}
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
        {hub.at === "disconnected" && (
          <>
            <Group>GitHub</Group>
            <Row
              mark={<RepoMark github />}
              title={connecting ? "Opening GitHub…" : "Connect GitHub"}
              sub={owner ? "Pick from the repositories you can push to" : "Start a repository on roll first: it gives you a name here"}
              disabled={connecting || !owner}
              done={false}
              onClick={connect}
            />
          </>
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
      {/* Where more would come from, said once at the foot: GitHub not set up here, or roll's App sees too little. */}
      {(hub.at === "listed" || (hub.at === "none" && !hub.setUp)) && (
        <div className="flex shrink-0 items-center gap-2 border-t border-line px-3 py-2 text-[11px] text-subtle">
          <GitHubMark className="size-3.5 shrink-0" />
          {hub.at === "none" ? (
            <span className="min-w-0 flex-1">GitHub isn&apos;t set up on this roll yet: its operator adds roll&apos;s GitHub App.</span>
          ) : (
            <>
              <span className="min-w-0 flex-1 truncate">
                {seesNothing ? "roll can't see any repository yet." : hub.truncated ? "More than fit here: search for it." : hub.login ? `Connected as ${hub.login}` : "Not listed?"}
              </span>
              {hub.installUrl && (
                <a href={hub.installUrl} target="_blank" rel="noreferrer" className="flex shrink-0 items-center gap-1 text-muted transition-colors hover:text-fg">
                  {seesNothing ? "Install roll on GitHub" : "Give roll access on GitHub"} <ExternalLink className="size-3.5" />
                </a>
              )}
            </>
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
export function useRepoOwner() {
  const [owners, setOwners] = useState<Owner[] | null>(null);
  const [owner, setOwner] = useState("");
  // A new organisation instead of one of `owners`.
  const [org, setOrg] = useState(false);
  const [typed, setTyped] = useState("");
  useEffect(() => {
    let live = true;
    Promise.all([codeApi.owners().catch(() => [] as Owner[]), shownOwner()]).then(([list, shown]) => {
      if (!live) return;
      setOwners(list);
      setOwner((list.find((o) => o.name === shown) ?? list.find((o) => o.kind === "user") ?? list[0])?.name ?? "");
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
      const made = await codeApi.createOwner(typed, first ? "user" : "org");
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
              <NameHint status={at.status} available={`roll.sh/${at.typed} is yours`} />
            ) : (
              <span className="block h-4 text-[11px] text-subtle">{at.first ? "Your repositories sit under it: roll.sh/name." : "Its repositories sit under it: roll.sh/name."}</span>
            )}
          </span>
        </>
      )}
    </>
  );
}
