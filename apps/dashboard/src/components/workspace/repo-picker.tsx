import { ArrowLeft, Building2, Link2, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { walkArrows } from "@/components/menu-keys";
import { codeApi, validOwnerName, validRepoName, type HostConnection, type HostKind, type Owner, type Repo } from "@/lib/code-api";
import { connectionName, HOST_ORDER, HOSTS } from "@/lib/hosts";
import { pickKey, type RepoPick } from "@/lib/project-repos";
import { useSiteHost } from "@/lib/site";
import { ago } from "@/lib/time";
import { resourceKey } from "@/lib/workspace-resources";
import { managesOrg, orgsApi, type Org } from "@/lib/orgs-api";
import { addOrg, orgsState, scopedOrg } from "@/lib/org-scope";
import { isAdmin } from "@/lib/queue";
import { useWorkspace } from "@/lib/workspace-store";
import { shownOwner } from "../agents/use-connection";
import { Select } from "../agents/ui/select";
import { GitRemoteForm, HostCredentials, HostRepoList, useConnections, useHostKinds } from "../code/connect-host";
import { HostIcon, RepoMark } from "../code/host-mark";
import { NameHint, useOwnerName } from "../code/names";
import { Skeleton } from "../loading";
import { Portrait } from "../repo/avatar";
import { GithubLead, useGithub, useGithubTrip } from "./github-import";
import { FootButton, Group, MakeHead, MoreElsewhere, PickFoot, PickRow, PickRowsLoading, SearchField, Tile, useStepFocus } from "./pick-row";

/** A step of connecting a repository from another host (`ConnectFlow`). */
type Flow =
  /** A new connection to a host that takes a token. */
  | { at: "host"; kind: Exclude<HostKind, "github" | "git"> }
  /** Where to connect from: the owner's connections, every other host, any git remote. */
  | { at: "hosts" }
  /** One connection's repositories. */
  | { at: "repos"; connection: HostConnection }
  /** A plain git remote by its URL. */
  | { at: "git" };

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

/** `owner/name`, the owner quieter: the name is what's looked for. */
export function RepoName({ full }: { full: string }) {
  const at = full.lastIndexOf("/") + 1;
  return (
    <>
      {at > 0 && <span className="text-subtle">{full.slice(0, at)}</span>}
      <span className="font-medium">{full.slice(at)}</span>
    </>
  );
}

/**
 * One searchable list of every repository a project could take: those on roll that are in no
 * project, then GitHub's, newest push first (the person's own connection: "Continue with GitHub"
 * until there is one, "Install on GitHub" until the App reaches something; every trip comes back to
 * `returnTo`). Its foot has the two other ways: a new one (named after what's typed), and another
 * host (the owner's connections, a new one, any git remote), connected in the list's own box.
 * Picking a repository tells the caller, which makes it.
 */
export function RepoPicker({
  owner,
  suggest,
  taken,
  returnTo,
  onLeave,
  onPick,
  onClose,
  title,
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
  /** With `title`: the list heads the popup it's in, and each step's header has its close. */
  onClose?: () => void;
  title?: string;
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
  const trip = useGithubTrip(owner, returnTo, onLeave, hub);
  // Connecting a repository from another host, in the list's own box.
  const [hosts, setHosts] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (autoFocus && !hosts) requestAnimationFrame(() => input.current?.focus());
  }, [autoFocus, hosts]);
  // While it's searched the list keeps the height it had: fewer matches don't move the field being typed in.
  const list = useRef<HTMLDivElement>(null);
  const [held, setHeld] = useState<number>();
  const search = (next: string) => {
    if (!q.trim() && next.trim()) setHeld(list.current?.offsetHeight);
    else if (!next.trim()) setHeld(undefined);
    setQ(next);
  };
  // Back from GitHub in another tab (an installation's settings): what the App reaches has changed.
  useEffect(() => {
    const on = () => document.visibilityState === "visible" && reload();
    document.addEventListener("visibilitychange", on);
    return () => document.removeEventListener("visibilitychange", on);
  }, [reload]);

  const needle = q.trim().toLowerCase();
  const match = (s: string) => s.toLowerCase().includes(needle);
  const placed = new Set(ws.projects.flatMap((p) => p.resources.map(resourceKey)));
  const loose = (repos ?? []).filter((r) => !placed.has(resourceKey({ kind: "repo", ref: r.full_name })) && match(r.full_name));
  // A GitHub repository roll already mirrors is that roll repository: listed once, under "On roll".
  // Every account's together, the one pushed to last first: that's the one being worked on.
  const github =
    hub.at === "listed"
      ? hub.accounts
          .flatMap((a) => a.repos.filter((r) => !r.connected_repo && match(r.full_name)).map((repo) => ({ installation: a.id, repo })))
          .sort((a, b) => (b.repo.pushed_at ?? 0) - (a.repo.pushed_at ?? 0))
      : [];
  const fresh = (needle ? q.trim() : suggest).replace(/\s+/g, "-");
  const make: RepoPick | null = validRepoName(fresh) ? { type: "new", name: fresh, visibility: "private" } : null;
  const loading = repos === null || hub.at === "loading";
  const firstGithub = github.find((g) => !g.repo.readOnly);
  const first: RepoPick | null = loose[0] ? { type: "existing", repo: loose[0] } : firstGithub ? { type: "github", ...firstGithub } : make;
  const has = (p: RepoPick) => taken?.has(pickKey(p)) ?? false;
  const now = Date.now() / 1000;

  if (hosts) return <ConnectFlow owner={owner} className={flowClassName ?? className} onExit={() => setHosts(false)} onPick={onPick} onClose={onClose} />;

  return (
    <div className={`flex min-h-0 flex-col ${className}`} onKeyDown={walkArrows}>
      {title ? <MakeHead title={title} onClose={onClose} /> : <div className="h-3 shrink-0" />}
      <SearchField ref={input} value={q} onChange={search} onEnter={() => first && !has(first) && onPick(first)} placeholder="Search repositories" label="Search repositories" />
      <div ref={list} style={{ minHeight: held }} aria-busy={loading} className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5 [scrollbar-width:none]">
        {!needle && (
          <GithubLead
            hub={hub}
            owner={owner}
            leaving={trip.leaving}
            problem={trip.problem}
            requested={trip.back?.outcome === "requested"}
            onConnect={trip.connect}
            onInstall={trip.install}
            onRetry={reload}
          />
        )}
        {loose.length > 0 && <Group>On roll</Group>}
        {loose.map((r) => {
          const pick: RepoPick = { type: "existing", repo: r };
          return <PickRow key={r.id} mark={<RepoMark host={r.source} />} title={<RepoName full={r.full_name} />} locked={r.visibility === "private"} action="Add" done={has(pick)} onClick={() => onPick(pick)} />;
        })}

        {github.length > 0 && <Group>GitHub</Group>}
        {github.map((g) => {
          const pick: RepoPick = { type: "github", ...g };
          const r = g.repo;
          return (
            <PickRow
              key={r.full_name}
              mark={<RepoMark host="github" />}
              title={<RepoName full={r.full_name} />}
              tip={r.readOnly ? "Read only for you on GitHub, so roll can't mirror it" : undefined}
              locked={r.private}
              note={r.readOnly ? "Read only" : r.pushed_at ? ago(r.pushed_at, now) : undefined}
              action="Import"
              disabled={r.readOnly}
              done={has(pick)}
              onClick={() => onPick(pick)}
            />
          );
        })}
        {loading && <PickRowsLoading rows={loose.length ? 4 : 6} />}

        {needle && !loading && !loose.length && !github.length && (
          <p className="px-2 pt-2 pb-1 text-[12.5px] text-muted">{make ? `Nothing here is called “${q.trim()}”.` : "Nothing matches, and that isn't a name a repository can have."}</p>
        )}
        {needle && make && (
          <PickRow
            mark={
              <Tile>
                <Plus className="size-3.5" strokeWidth={1.5} />
              </Tile>
            }
            title={
              <>
                Create <span className="font-medium">{fresh}</span>
              </>
            }
            note="New on roll"
            done={has(make)}
            onClick={() => onPick(make)}
          />
        )}
        {!needle && !loading && !loose.length && !github.length && (hub.at === "none" || hub.at === "listed") && (
          <p className="px-2 py-3 text-[12.5px] leading-relaxed text-pretty text-muted">
            {hub.at === "none" && !hub.setUp ? "No repositories yet, and GitHub isn't set up on this roll. Start a new one, or bring one from another host." : "No repositories yet. Start a new one, or bring one from another host."}
          </p>
        )}
        {/* What roll isn't given on GitHub is a trip there and back (the person's own GitHub), or the operator's page. */}
        {hub.at === "listed" && hub.login && hub.installations > 0 && (
          <MoreElsewhere onClick={trip.install} disabled={trip.leaving}>
            {trip.leaving ? "Opening GitHub…" : hub.truncated ? "More than fit here: search, or add repositories on GitHub" : trip.back?.outcome === "requested" ? "Asked the organisation's owners to approve roll. Add repositories on GitHub" : "Missing one? Add repositories on GitHub"}
          </MoreElsewhere>
        )}
        {hub.at === "listed" && !hub.login && hub.installUrl && <MoreElsewhere href={hub.installUrl}>Missing one? Give roll access on GitHub</MoreElsewhere>}
        {error && <p className="px-2 py-2 text-[12px] text-danger">{error}</p>}
      </div>
      <PickFoot>
        <FootButton icon={<Plus strokeWidth={1.5} />} onClick={() => onPick(make ?? { type: "new", name: validRepoName(suggest) ? suggest : "app", visibility: "private" })}>
          New repository
        </FootButton>
        <FootButton end icon={<Link2 strokeWidth={1.5} />} label="From another host: GitLab, Bitbucket, Gitea, Forgejo, Azure DevOps or any git remote" onClick={() => setHosts(true)}>
          From another host
        </FootButton>
      </PickFoot>
    </div>
  );
}

/**
 * Connecting a repository from a host other than roll and GitHub (which has its own place in the
 * lists): `owner`'s connections, every other host this server connects to (a new connection, its
 * token checked with the host), then any git remote. Picking a repository tells the caller, which
 * makes it. Back from the list of hosts is `onExit`.
 */
export function ConnectFlow({
  owner,
  onPick,
  onExit,
  onClose,
  className = "",
}: {
  owner: string;
  onPick: (p: RepoPick) => void;
  onExit: () => void;
  /** In a popup of its own: its header closes it. */
  onClose?: () => void;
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
  const box = useStepFocus(flow.at);
  const kind = flow.at === "host" ? flow.kind : flow.at === "repos" ? flow.connection.kind : flow.at === "git" ? "git" : null;
  const title = flow.at === "hosts" ? "From another host" : flow.at === "host" ? `Connect ${HOSTS[flow.kind].name}` : flow.at === "repos" ? connectionName(flow.connection) : "Any git remote";
  return (
    <div ref={box} tabIndex={-1} className={`flex min-h-0 flex-col outline-none ${className}`} onKeyDown={(e) => e.key === "Escape" && !e.defaultPrevented && (e.stopPropagation(), back())}>
      {onClose ? (
        <MakeHead title={title} mark={kind && <RepoMark host={kind} />} onBack={back} onClose={onClose} />
      ) : (
        <div className="flex shrink-0 items-center gap-2 border-b border-line px-2 py-2">
          <button type="button" onClick={back} aria-label="Back" className="grid size-6 place-items-center rounded-md text-muted hover:bg-fg/[0.06] hover:text-fg">
            <ArrowLeft className="size-3.5" />
          </button>
          {kind && <HostIcon kind={kind} className="size-3.5 shrink-0 text-muted" />}
          <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium">{title}</span>
        </div>
      )}
      {flow.at === "hosts" ? (
        <div className="rise min-h-0 flex-1 overflow-y-auto px-1.5 py-1.5 [scrollbar-width:none]" onKeyDown={walkArrows}>
          {kinds === null && <PickRowsLoading rows={5} />}
          {mine.length > 0 && <Group>Connected</Group>}
          {mine.map((c) => (
            <PickRow
              key={c.id}
              mark={<RepoMark host={c.kind} />}
              title={<span className="font-medium">{connectionName(c)}</span>}
              sub={c.refused_at ? "Refused its token: replace it on the owner's page" : c.repos.length ? `${c.repos.length} on roll` : undefined}
              onClick={() => setFlow({ at: "repos", connection: c })}
            />
          ))}
          {mine.length > 0 && tokenHosts.length > 0 && <Group>Connect another</Group>}
          {tokenHosts.map((k) => (
            <PickRow key={k} mark={<RepoMark host={k} />} title={<span className="font-medium">{HOSTS[k].name}</span>} sub={HOSTS[k].blurb} disabled={!owner} onClick={() => setFlow({ at: "host", kind: k })} />
          ))}
          {gitRemote && <PickRow mark={<RepoMark host="git" />} title={<span className="font-medium">Any git remote</span>} sub="By its HTTPS URL" onClick={() => setFlow({ at: "git" })} />}
          {!owner && tokenHosts.length > 0 && <p className="px-2 py-2 text-[12px] text-subtle">Start a repository on roll first: it gives you a name to connect hosts under.</p>}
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
        <div className="rise min-h-0 flex-1 overflow-y-auto px-4 pt-2 pb-4 [scrollbar-width:none]">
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

/**
 * Who a new repository is made under: one of the owners the caller can make repositories for (the
 * one the dashboard shows first), a new organisation, or, with no owner yet, the name they claim
 * on roll. A name that's typed is only made by `ensure`, when the repository is.
 */
/** `inProject`: the project's owner (`usr_…`, `org_…`): an org's project makes its repos under
 * the org when the person manages it. `on`: whether repositories can be made here, nothing is asked otherwise. */
export function useRepoOwner(inProject?: string, on = true) {
  const [owners, setOwners] = useState<Owner[] | null>(null);
  const [owner, setOwner] = useState("");
  // A new organisation instead of one of `owners`.
  const [org, setOrg] = useState(false);
  const [typed, setTyped] = useState("");
  useEffect(() => {
    if (!on) return;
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
  }, [on]);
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

const field = "h-9 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12.5px] outline-none placeholder:text-subtle focus:border-accent/60";
const NEW_ORG = "+new";

/** Which owner, from those the caller makes repositories for. */
export function OwnerSelect({ at, newOrg = true, className }: { at: RepoOwner; newOrg?: boolean; className?: string }) {
  return (
    <Select
      label="Owner"
      value={at.org ? NEW_ORG : at.owner}
      onChange={(v) => {
        at.setOrg(v === NEW_ORG);
        if (v !== NEW_ORG) at.setOwner(v);
      }}
      options={[
        ...(at.owners ?? []).map((o) => ({ value: o.name, label: o.name, hint: o.kind === "org" ? "organisation" : undefined, icon: <Portrait name={o.name} size={16} org={o.kind === "org"} /> })),
        ...(newOrg ? [{ value: NEW_ORG, label: "New organisation…", icon: <Building2 className="size-4 text-muted" strokeWidth={1.5} /> }] : []),
      ]}
      className={className}
    />
  );
}

/** The owner's control, under the caller's own label: nothing until the owners are known. */
export function OwnerField({ at, newOrg = true }: { at: RepoOwner; newOrg?: boolean }) {
  const site = useSiteHost();
  if (at.owners === null) return <Skeleton className="h-9 w-full rounded-lg" />;
  return (
    <>
      {!at.first && <OwnerSelect at={at} newOrg={newOrg} className="h-9" />}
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
