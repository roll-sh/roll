import { useNavigate } from "@tanstack/react-router";
import { Check, Copy, Ellipsis, KeyRound, Plus, Trash2 } from "lucide-react";
import { useRef, useState } from "react";
import { Link } from "@/components/link";
import { codeApi, type HostConnection, type HostKind, type Repo } from "@/lib/code-api";
import { connectionName, connectionWhere, HOST_ORDER, HOSTS, hostLabel, remoteHost } from "@/lib/hosts";
import { realise, type RepoPick } from "@/lib/project-repos";
import { formatCount } from "@/lib/search-clusters";
import { RepoDetails } from "../workspace/new-repo";
import { ago, btn, Connecting, danger, Panel, useCopy } from "../ui";
import { useDismiss, walkArrows } from "../menu-keys";
import { HostCredentials, HostRepoList, Problem, ReplaceToken, useConnections, useHostKinds } from "./connect-host";
import { HostIcon } from "./host-mark";

type TokenHost = Exclude<HostKind, "github" | "git">;

/** The account a connection acts as, in the host's terms, when it has one to say. */
function account(c: HostConnection): string | null {
  if (c.kind === "bitbucket") return c.username ? `API token of ${c.username}` : "access token";
  if (c.kind === "bitbucket-dc") return "HTTP access token";
  if (c.kind === "gitlab") return c.scheme === "oauth" ? "OAuth token" : "access token";
  if (c.kind === "azure") return c.scheme === "entra" ? "Entra token" : "personal access token";
  return "access token";
}

/**
 * An owner's connections to git hosts (docs/code/hosts.md, "Connections"): which hosts, as whom,
 * and the repositories each keeps connected. Adding one checks its token with the host; each
 * brings in more of its repositories, with the same list and form as a project's Add a
 * repository; one whose token the host refused says so and takes a new token in place; removing
 * one forgets the token and leaves its repositories on roll, disconnected, until each is connected
 * again. Only someone who manages the owner sees this.
 */
export function HostConnections({ owner, repos = [], onMade }: { owner: string; /** The owner's repositories, for their imports' progress. */ repos?: Repo[]; /** A repository was brought in. */ onMade?: (r: Repo) => void }) {
  const { connections, error: loadError, reload } = useConnections(owner);
  const kinds = useHostKinds();
  const [adding, setAdding] = useState<TokenHost | "choose" | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [bringing, setBringing] = useState<string | null>(null);
  const [replacing, setReplacing] = useState<string | null>(null);
  const imports = new Map(repos.map((r) => [r.full_name, r.import]));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const offered = HOST_ORDER.filter((k): k is TokenHost => k !== "github" && k !== "git" && !!kinds?.some((h) => h.kind === k && h.available));

  const remove = async (c: HostConnection) => {
    setBusy(true);
    setError(null);
    try {
      await codeApi.deleteHostConnection(owner, c.id);
      setRemoving(null);
      reload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
    setBusy(false);
  };

  return (
    <Panel
      title="Connected hosts"
      aside={
        offered.length > 0 &&
        !adding && (
          <button type="button" onClick={() => setAdding("choose")} className={btn}>
            <Plus className="size-3.5" /> Add a connection
          </button>
        )
      }
    >
      <p className="border-b border-line px-5 py-3 text-[12.5px] leading-relaxed text-muted">
        roll is where these repositories live and land; each host keeps a mirror. A connection is {owner}&apos;s token for one host. GitHub connects through roll&apos;s
        GitHub App instead, and a plain git remote keeps its login with its repository.
      </p>
      {adding && (
        <div className="rise border-b border-line px-5 py-4">
          {adding === "choose" ? (
            <div>
              <p className="mb-2 text-[12px] text-subtle">Which host?</p>
              <div className="grid gap-1.5 sm:grid-cols-2">
                {offered.map((k) => (
                  <button
                    key={k}
                    type="button"
                    onClick={() => setAdding(k)}
                    className="flex items-center gap-2.5 rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-left transition-colors hover:border-line-3 inset-shadow-highlight"
                  >
                    <HostIcon kind={k} className="size-4 shrink-0 text-muted" />
                    <span className="min-w-0 leading-tight">
                      <span className="block text-[12.5px] font-medium">{HOSTS[k].name}</span>
                      <span className="block truncate text-[11px] text-subtle">{HOSTS[k].blurb}</span>
                    </span>
                  </button>
                ))}
              </div>
              <button type="button" onClick={() => setAdding(null)} className="mt-3 text-[12px] text-muted hover:text-fg">
                Cancel
              </button>
            </div>
          ) : (
            <div className="max-w-xl">
              <p className="mb-3 flex items-center gap-2 text-[13px] font-medium">
                <HostIcon kind={adding} className="size-4 text-muted" /> Connect {HOSTS[adding].name}
              </p>
              <HostCredentials
                key={adding}
                owner={owner}
                kind={adding}
                footer={
                  <button type="button" onClick={() => setAdding("choose")} className="h-7 rounded-md px-2 text-[12px] text-muted hover:bg-fg/[0.05] hover:text-fg">
                    Back
                  </button>
                }
                onConnected={(c) => {
                  setAdding(null);
                  reload();
                  // What a connection is for: its repositories, listed at once.
                  setBringing(c.id);
                }}
              />
            </div>
          )}
        </div>
      )}
      {error && (
        <div className="border-b border-line px-5 py-3">
          <Problem>{error}</Problem>
        </div>
      )}
      {connections === null ? (
        <div className="px-5 py-4">
          <Connecting shape="lines" rows={2} label="Reading connections…" />
        </div>
      ) : loadError ? (
        <p className="px-5 py-4 text-[12px] text-danger">{loadError}</p>
      ) : connections.length === 0 ? (
        <p className="px-5 py-4 text-[12px] text-subtle">No connections yet. Add one to bring in repositories from GitLab, Bitbucket, Gitea, Forgejo or Azure DevOps.</p>
      ) : (
        <ul aria-label="Connections">
          {connections.map((c) => (
            <li key={c.id} className="border-b border-line px-5 py-3.5 last:border-0">
              <div className="flex items-start gap-3">
                <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight">
                  <HostIcon kind={c.kind} className="size-3.5" />
                </span>
                <div className="min-w-0 flex-1">
                  <p className="flex flex-wrap items-baseline gap-x-2 text-[13px]">
                    <span className="font-medium">{c.label || hostLabel(c)}</span>
                    <span className="font-mono text-[12px] text-muted">{connectionWhere(c)}</span>
                  </p>
                  <p className="mt-0.5 text-[11.5px] text-subtle">
                    {account(c)}
                    {c.created_by ? ` · added by ${c.created_by}` : ""} · {ago(c.created_at)}
                  </p>
                  {c.refused_at && replacing !== c.id && (
                    <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1.5 rounded-lg border border-danger/40 bg-danger/5 px-2.5 py-2 text-[12px] leading-snug">
                      <span className="min-w-0 flex-1 text-muted">
                        <span className="text-danger">{remoteHost(c)} refused this token</span> {ago(c.refused_at)}: it was revoked or expired.{" "}
                        {c.repos.length > 0 ? `Nothing syncs with ${c.repos.length === 1 ? "its repository" : `its ${c.repos.length} repositories`} until it's replaced.` : ""}
                      </span>
                      <button type="button" onClick={() => setReplacing(c.id)} className={btn}>
                        <KeyRound className="size-3.5" strokeWidth={1.5} /> Replace token
                      </button>
                    </div>
                  )}
                  <div className="mt-2 flex flex-wrap items-center gap-1.5">
                    {c.repos.length === 0 && <span className="text-[11.5px] text-subtle">No repository yet.</span>}
                    {c.repos.map((full) => {
                      const im = imports.get(full);
                      return (
                        <Link key={full} href={`/${full}`} className="inline-flex items-center min-h-6 rounded-md border border-line-2 px-1.5 py-0.5 font-mono text-[11px] text-muted transition-colors hover:border-line-3 hover:text-fg">
                          {full}
                          {im?.state === "importing" && (
                            <span className="shimmer ml-1.5 font-sans">
                              importing {formatCount(im.commits)}
                              {im.total ? ` of ${formatCount(im.total)}` : ""} commits
                            </span>
                          )}
                        </Link>
                      );
                    })}
                    {bringing !== c.id && (
                      <button
                        type="button"
                        onClick={() => setBringing(c.id)}
                        className="min-h-6 inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11.5px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-fg"
                      >
                        <Plus className="size-3.5" /> Bring in a repository
                      </button>
                    )}
                  </div>
                </div>
                {removing !== c.id && <RowMenu connection={c} onRemove={() => setRemoving(c.id)} onReplace={() => setReplacing(c.id)} />}
              </div>
              {replacing === c.id && (
                <div className="rise mt-3 max-w-xl rounded-lg border border-line-2 bg-canvas p-3.5">
                  <p className="mb-3 flex items-center gap-2 text-[13px] font-medium">
                    <HostIcon kind={c.kind} className="size-4 text-muted" /> Replace the token for {connectionName(c)}
                  </p>
                  <ReplaceToken
                    owner={owner}
                    connection={c}
                    onCancel={() => setReplacing(null)}
                    onReplaced={() => {
                      setReplacing(null);
                      reload();
                    }}
                  />
                </div>
              )}
              {bringing === c.id && (
                <BringIn
                  owner={owner}
                  connection={c}
                  onClose={() => setBringing(null)}
                  onMade={(r) => {
                    setBringing(null);
                    reload();
                    onMade?.(r);
                  }}
                />
              )}
              {removing === c.id && (
                <div className="rise mt-3 rounded-lg border border-danger/40 bg-danger/5 p-3.5 text-[12.5px] leading-relaxed text-muted">
                  <p>
                    roll forgets the token.{" "}
                    {c.repos.length > 0 ? (
                      <>
                        {c.repos.length === 1 ? "Its repository stays" : `Its ${c.repos.length} repositories stay`} on roll and keep landing, but disconnected from {remoteHost(c)}: nothing is pushed
                        there or read from there until {c.repos.length === 1 ? "it's" : "each is"} reconnected through another connection.
                      </>
                    ) : (
                      "No repository uses it."
                    )}{" "}
                    roll&apos;s webhooks stay on {remoteHost(c)} until you delete them there.
                  </p>
                  <div className="mt-3 flex gap-2">
                    <button type="button" disabled={busy} onClick={() => void remove(c)} className={danger}>
                      {busy ? <span className="shimmer">Removing…</span> : "Remove connection"}
                    </button>
                    <button type="button" onClick={() => setRemoving(null)} className={btn}>
                      Cancel
                    </button>
                  </div>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

/**
 * One connection's repositories, in its row: the picker a project's Add a repository uses, then the
 * same name and visibility. What's made belongs to this owner and goes on no project's canvas; its
 * import shows in the row as it runs. One already on roll opens.
 */
function BringIn({ owner, connection, onClose, onMade }: { owner: string; connection: HostConnection; onClose: () => void; onMade: (r: Repo) => void }) {
  const [pick, setPick] = useState<Extract<RepoPick, { type: "host" }> | null>(null);
  const navigate = useNavigate();
  return (
    <div
      className={`rise mt-3 flex max-w-2xl flex-col overflow-hidden rounded-lg border border-line-2 bg-canvas ${pick ? "" : "h-[22rem]"}`}
      onKeyDown={(e) => e.key === "Escape" && !pick && (e.stopPropagation(), onClose())}
    >
      {pick ? (
        <RepoDetails pick={pick} suggest={pick.repo.path} make={(o, over) => realise(pick, o, over)} onBack={() => setPick(null)} onClose={onClose} onMade={onMade} />
      ) : (
        <>
          <div className="flex shrink-0 items-center gap-2 border-b border-line py-1.5 pr-1.5 pl-3">
            <span className="min-w-0 flex-1 truncate text-[12px] text-muted">Bring in a repository from {connectionName(connection)}</span>
            <button type="button" onClick={onClose} className="h-6 rounded-md px-2 text-[11.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
              Cancel
            </button>
          </div>
          <HostRepoList
            owner={owner}
            connection={connection}
            className="min-h-0 flex-1"
            onPick={(repo) => (repo.connected_repo ? void navigate({ href: `/${repo.connected_repo}` }) : setPick({ type: "host", owner, connection, repo }))}
          />
        </>
      )}
    </div>
  );
}

/** A connection's quieter actions: its id for the CLI and the API, a new token, and removing it. */
function RowMenu({ connection: c, onRemove, onReplace }: { connection: HostConnection; onRemove: () => void; onReplace: () => void }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const { copied, copy } = useCopy();
  useDismiss(open, () => setOpen(false), root, trigger);
  const item = "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12.5px] transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07]";
  return (
    <div ref={root} className="relative shrink-0" onKeyDown={walkArrows}>
      <button
        ref={trigger}
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        aria-haspopup="menu"
        aria-label={`More for ${connectionName(c)}`}
        className="grid size-7 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.05] hover:text-fg"
      >
        <Ellipsis className="size-3.5" strokeWidth={1.5} />
      </button>
      {open && (
        <div role="menu" className="rise absolute top-full right-0 z-30 mt-1 w-60 rounded-xl border border-line-2 bg-popover p-1 shadow-pop inset-shadow-highlight">
          <button type="button" role="menuitem" className={item} onClick={() => copy(c.id, c.id)}>
            {copied === c.id ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5 text-muted" strokeWidth={1.5} />}
            <span className="min-w-0 flex-1 leading-tight">
              <span className="block">{copied === c.id ? "Copied" : "Copy connection id"}</span>
              <span className="block truncate font-mono text-[10.5px] text-subtle">{c.id}</span>
            </span>
          </button>
          <button
            type="button"
            role="menuitem"
            className={item}
            onClick={() => {
              setOpen(false);
              onReplace();
            }}
          >
            <KeyRound className="size-3.5 text-muted" strokeWidth={1.5} /> Replace token
          </button>
          <button
            type="button"
            role="menuitem"
            className={`${item} text-danger`}
            onClick={() => {
              setOpen(false);
              onRemove();
            }}
          >
            <Trash2 className="size-3.5" strokeWidth={1.5} /> Remove connection
          </button>
        </div>
      )}
    </div>
  );
}
