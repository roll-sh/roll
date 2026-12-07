/**
 * Connecting roll code to a git host other than GitHub's App (docs/code/hosts.md): an owner's
 * connection made with a token, the repositories one reaches, and a plain git remote by its URL.
 * The workspace's repository picker, a repository's Reconnect and the owner's connections all use
 * these, so a host is set up the same way wherever it starts.
 *
 * A token is typed into a password field, sent once to the API, and dropped with the form: never
 * echoed back, never kept in browser storage.
 */

import { ArrowUpRight, Check, CircleSlash, LoaderCircle, Lock, Search } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { codeApi, type HostConnection, type HostInfo, type HostKind, type HostRepo } from "@/lib/code-api";
import { HOSTS, remoteHost, remoteUrlProblem } from "@/lib/hosts";
import { Connecting, enterSubmits } from "../ui";
import { walkArrows } from "../menu-keys";
import { HostIcon } from "./host-mark";

export const field =
  "h-8 w-full rounded-lg border border-line-2 bg-canvas px-2.5 font-mono text-[12px] outline-none transition-colors placeholder:text-subtle focus:border-accent/60";
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** The hosts this server connects to (`null` while asking; empty when the server can't say). */
export function useHostKinds(): HostInfo[] | null {
  const [hosts, setHosts] = useState<HostInfo[] | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.hosts().then(
      (r) => live && setHosts(r.hosts),
      () => live && setHosts([]),
    );
    return () => {
      live = false;
    };
  }, []);
  return hosts;
}

/** An owner's connections (`null` while asking; empty for someone who can't manage the owner). */
export function useConnections(owner: string) {
  const [list, setList] = useState<HostConnection[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [n, setN] = useState(0);
  useEffect(() => {
    if (!owner) return setList([]);
    let live = true;
    codeApi.hostConnections(owner).then(
      (r) => live && (setList(r.connections), setError(null)),
      (e) => live && (setList([]), setError(message(e))),
    );
    return () => {
      live = false;
    };
  }, [owner, n]);
  return { connections: list, error, reload: useCallback(() => setN((x) => x + 1), []) };
}

/** A field's label and hint, tied to its control by id (the hint as its description). */
export function Labelled({ label, hint, children }: { label: string; hint?: ReactNode; children: (id: string, describedBy: string | undefined) => ReactNode }) {
  const id = useId();
  return (
    <div>
      <label htmlFor={id} className="mb-1 block text-[11px] font-medium text-subtle">
        {label}
      </label>
      {children(id, hint ? `${id}-hint` : undefined)}
      {hint && (
        <p id={`${id}-hint`} className="mt-1 text-[11px] leading-snug text-pretty text-subtle">
          {hint}
        </p>
      )}
    </div>
  );
}

/** A token's field: a password field the browser won't offer to save or fill. */
function TokenField({ label, value, onChange, placeholder, hint }: { label: string; value: string; onChange: (v: string) => void; placeholder: string; hint?: ReactNode }) {
  return (
    <Labelled label={label} hint={hint}>
      {(id, described) => (
        <input
          id={id}
          aria-describedby={described}
          type="password"
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={placeholder}
          autoComplete="new-password"
          spellCheck={false}
          data-1p-ignore
          data-lpignore="true"
          className={field}
        />
      )}
    </Labelled>
  );
}

export function Problem({ children }: { children: ReactNode }) {
  return (
    <p role="alert" className="rounded-lg border border-danger/40 bg-danger/10 px-2.5 py-2 text-[11.5px] leading-relaxed text-danger">
      {children}
    </p>
  );
}

/**
 * A form's primary button. These forms are never `<form>`s: they sit inside others (New project's),
 * so Enter in a field submits through `enterSubmits` on the container and this is a plain button.
 */
export function Submit({ busy, disabled, children, busyLabel, onClick }: { busy: boolean; disabled: boolean; children: ReactNode; busyLabel: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled || busy}
      className="flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50"
    >
      {busy && <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" />}
      {busy ? busyLabel : children}
    </button>
  );
}

/**
 * A connection to `kind` for `owner`: the host's address where it has no single public one, exactly
 * the credential fields it takes, and beside them which token to create where. The API checks the
 * token with the host before keeping it; what it says when it doesn't is shown as it said it.
 */
export function HostCredentials({
  owner,
  kind,
  onConnected,
  footer,
  base: initialBase,
}: {
  owner: string;
  kind: Exclude<HostKind, "github" | "git">;
  /** The address to start from (reconnecting a repository on a known server). */
  base?: string;
  onConnected: (c: HostConnection) => void;
  /** Beside the submit button (a Back or Cancel). */
  footer?: ReactNode;
}) {
  const host = HOSTS[kind];
  const [scheme, setScheme] = useState(0);
  const cred = host.credentials[scheme];
  // gitlab.com is the API's default and stays unsaid; any other known address is kept.
  const [base, setBase] = useState(host.base && initialBase && initialBase !== "https://gitlab.com" ? initialBase : "");
  const [workspace, setWorkspace] = useState("");
  const [email, setEmail] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // GitLab's public address is the default; Gitea's and Azure's are always the person's own.
  const baseNeeded = !!host.base && kind !== "gitlab";
  const ready = !!token.trim() && (!baseNeeded || !!base.trim()) && (!host.workspace || !!workspace.trim()) && (!cred.email || !!email.trim());

  const submit = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    try {
      const made = await codeApi.createHostConnection(owner, {
        kind,
        token: token.trim(),
        ...(base.trim() ? { base_url: base.trim() } : {}),
        ...(cred.scheme ? { scheme: cred.scheme } : {}),
        ...(cred.email ? { username: email.trim() } : {}),
        ...(host.workspace ? { workspace: workspace.trim() } : {}),
      });
      onConnected({ ...made, repos: [] });
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3" onKeyDown={enterSubmits(ready && !busy, () => void submit())}>
      {host.base && (
        <Labelled label={host.base.label} hint={host.base.hint}>
          {(id, described) => (
            <input id={id} aria-describedby={described} value={base} onChange={(e) => setBase(e.target.value)} placeholder={host.base?.placeholder} inputMode="url" spellCheck={false} autoComplete="off" className={field} />
          )}
        </Labelled>
      )}
      {host.workspace && (
        <Labelled label="Workspace" hint="The workspace whose repositories roll lists: its id in bitbucket.org/<workspace>.">
          {(id, described) => (
            <input id={id} aria-describedby={described} value={workspace} onChange={(e) => setWorkspace(e.target.value)} placeholder="acme" spellCheck={false} autoComplete="off" className={field} />
          )}
        </Labelled>
      )}
      {host.credentials.length > 1 && (
        <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5" role="radiogroup" aria-label="Credential">
          {host.credentials.map((c, i) => (
            <button
              key={c.label}
              type="button"
              role="radio"
              aria-checked={i === scheme}
              onClick={() => setScheme(i)}
              className={`h-7 flex-1 rounded-md text-[12px] transition-colors duration-150 ${i === scheme ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
            >
              {c.label}
            </button>
          ))}
        </div>
      )}
      <Guide kind={kind} scheme={scheme} base={base} workspace={workspace} />
      {cred.email && (
        <Labelled label="Atlassian account email">
          {(id) => <input id={id} type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="you@example.com" spellCheck={false} autoComplete="email" className={field} />}
        </Labelled>
      )}
      <TokenField label={cred.label} value={token} onChange={setToken} placeholder={cred.placeholder} hint="roll checks it with the host, then keeps it sealed. It's never shown again." />
      {error && <Problem>{error}</Problem>}
      <div className="flex items-center gap-2">
        {footer}
        <span className="ml-auto" />
        <Submit busy={busy} disabled={!ready} busyLabel={`Checking with ${host.name}…`} onClick={() => void submit()}>
          Connect {host.name}
        </Submit>
      </div>
    </div>
  );
}

/**
 * A new token for a connection, in place (one its host refused, or rotated): the same host, address
 * and workspace, and the API keeps it only when it acts as the account the connection was made as,
 * so its repositories stay where they are.
 */
export function ReplaceToken({ owner, connection: c, onReplaced, onCancel }: { owner: string; connection: HostConnection; onReplaced: () => void; onCancel: () => void }) {
  const kind = c.kind as Exclude<HostKind, "github" | "git">;
  const host = HOSTS[kind];
  const at = Math.max(0, host.credentials.findIndex((x) => (x.scheme ?? null) === (c.scheme ?? null)));
  const cred = host.credentials[at];
  const [email, setEmail] = useState(c.username ?? "");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ready = !!token.trim() && (!cred.email || !!email.trim());
  // Who the token must act as, by a name a person knows (Bitbucket's account is a uuid).
  const who = c.kind === "bitbucket" ? c.username : c.account;
  const submit = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    try {
      await codeApi.replaceHostToken(owner, c.id, { token: token.trim(), ...(cred.email ? { username: email.trim() } : {}) });
      onReplaced();
    } catch (e) {
      setError(message(e));
      setBusy(false);
    }
  };
  return (
    <div className="space-y-3" onKeyDown={enterSubmits(ready && !busy, () => void submit())}>
      <Guide kind={kind} scheme={at} base={c.base_url} workspace={c.workspace ?? ""} />
      {cred.email && (
        <Labelled label="Atlassian account email">
          {(id) => <input id={id} type="email" value={email} onChange={(e) => setEmail(e.target.value)} placeholder="you@example.com" spellCheck={false} autoComplete="email" className={field} />}
        </Labelled>
      )}
      <TokenField
        label={`New ${cred.label.toLowerCase()}`}
        value={token}
        onChange={setToken}
        placeholder={cred.placeholder}
        hint={
          (who ? `It must act as ${who}, as the old one did, so its repositories stay where they are.` : "Its repositories stay connected, so it must reach each of them as the old one did.") +
          // GitLab makes a new bot for every access token: only a rotated one is the same account.
          (c.kind === "gitlab" ? " For a project or group access token, rotate it on GitLab: a new one has a new bot." : "")
        }
      />
      {error && <Problem>{error}</Problem>}
      <div className="flex items-center gap-2">
        <button type="button" onClick={onCancel} className="h-7 rounded-md px-2 text-[12px] text-muted hover:bg-fg/[0.05] hover:text-fg">
          Cancel
        </button>
        <span className="ml-auto" />
        <Submit busy={busy} disabled={!ready} busyLabel={`Checking with ${host.name}…`} onClick={() => void submit()}>
          Replace token
        </Submit>
      </div>
    </div>
  );
}

/** Which token to create, with which scopes, and a link to the host's own page for it. */
function Guide({ kind, scheme, base, workspace }: { kind: Exclude<HostKind, "github" | "git">; scheme: number; base: string; workspace: string }) {
  const cred = HOSTS[kind].credentials[scheme];
  return (
    <div className="rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-[11.5px] leading-relaxed text-muted inset-shadow-highlight">
      <p className="text-pretty">{cred.create}</p>
      <ul className="mt-1.5 flex flex-wrap gap-1" aria-label="Scopes">
        {cred.scopes.map((s) => (
          <li key={s} className="rounded border border-line-2 px-1.5 py-px font-mono text-[10.5px] text-fg">
            {s}
          </li>
        ))}
      </ul>
      {cred.note && <p className="mt-1.5 text-[11px] text-pretty text-subtle">{cred.note}</p>}
      <a href={cred.page({ base, workspace })} target="_blank" rel="noreferrer" className="mt-1.5 inline-flex items-center gap-1 text-accent hover:underline">
        Create it on {HOSTS[kind].name} <ArrowUpRight className="size-3.5" />
      </a>
    </div>
  );
}

/**
 * What one connection reaches, a page at a time, searched on the host. One this owner already
 * connected says so (picking it is that repository on roll); one the token can't push to can't be
 * mirrored, so it isn't offered.
 */
export function HostRepoList({ owner, connection, onPick, className = "" }: { owner: string; connection: HostConnection; onPick: (r: HostRepo) => void; className?: string }) {
  const [q, setQ] = useState("");
  const [repos, setRepos] = useState<HostRepo[] | null>(null);
  const [next, setNext] = useState<string | null>(null);
  const [more, setMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [n, setN] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  // Where it searches, as the person knows it: a self-hosted server by its address.
  const where = remoteHost(connection);
  useEffect(() => {
    requestAnimationFrame(() => input.current?.focus());
  }, []);
  useEffect(() => {
    let live = true;
    const t = setTimeout(
      () =>
        codeApi.hostRepos(owner, connection.id, { search: q.trim() || undefined }).then(
          (r) => live && (setRepos(r.repos), setNext(r.next), setError(null)),
          (e) => live && (setRepos([]), setNext(null), setError(message(e))),
        ),
      q ? 250 : 0,
    );
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [owner, connection.id, q, n]);
  const loadMore = () => {
    if (!next) return;
    setMore(true);
    codeApi.hostRepos(owner, connection.id, { search: q.trim() || undefined, cursor: next }).then(
      (r) => {
        setRepos((l) => [...(l ?? []), ...r.repos.filter((x) => !(l ?? []).some((y) => y.id === x.id))]);
        setNext(r.next);
        setMore(false);
      },
      (e) => {
        setError(message(e));
        setMore(false);
      },
    );
  };
  const first = repos?.find((r) => offered(r));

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
            e.preventDefault();
            if (first) onPick(first);
          }}
          placeholder={`Search ${where}…`}
          aria-label={`Search ${where} repositories`}
          spellCheck={false}
          autoComplete="off"
          className="min-w-0 flex-1 bg-transparent text-[12.5px] text-fg outline-none placeholder:text-subtle"
        />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-1 [scrollbar-width:none]" aria-busy={repos === null}>
        {repos === null && (
          <div className="px-2 py-2">
            <Connecting shape="lines" rows={3} label={`Asking ${where}…`} />
          </div>
        )}
        {repos?.map((r) => {
          const ok = offered(r);
          return (
            <button
              key={r.id}
              type="button"
              disabled={!ok}
              onClick={() => onPick(r)}
              className="flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-fg/[0.05] focus-visible:bg-fg/[0.07] disabled:hover:bg-transparent"
            >
              <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-muted inset-shadow-highlight">
                <HostIcon kind={connection.kind} />
              </span>
              <span className={`min-w-0 flex-1 leading-tight ${ok ? "" : "opacity-60"}`}>
                <span className="flex items-center gap-1.5 text-[12.5px] font-medium">
                  <span className="truncate font-mono text-[12px]">{r.path}</span>
                  {r.private && <Lock className="size-3.5 shrink-0 text-subtle" aria-label="private" />}
                </span>
                <span className="block truncate text-[11px] text-subtle">
                  {r.connected_repo
                    ? `Connected as ${r.connected_repo}`
                    : r.archived
                      ? `Archived on ${where}`
                      : r.can_push === false
                        ? "This token can't push to it, so roll couldn't send landings back"
                        : (r.description ?? r.default_branch ?? "")}
                </span>
              </span>
              {r.connected_repo ? <Check className="size-3.5 shrink-0 text-accent" aria-hidden /> : !ok && <CircleSlash className="size-3.5 shrink-0 text-subtle" aria-hidden />}
            </button>
          );
        })}
        {repos?.length === 0 && !error && (
          <p className="px-2 py-3 text-[12px] text-subtle">{q.trim() ? `Nothing on ${where} matches “${q.trim()}”.` : `This token reaches no repository on ${where} yet.`}</p>
        )}
        {next && (
          <button type="button" onClick={loadMore} disabled={more} className="mt-1 w-full rounded-lg px-2 py-1.5 text-[12px] text-muted hover:bg-fg/[0.05] hover:text-fg disabled:opacity-60">
            {more ? <span className="shimmer">Loading more…</span> : "Show more"}
          </button>
        )}
        {error && (
          <div className="px-1 py-1">
            <Problem>{error}</Problem>
            <button type="button" onClick={() => setN((x) => x + 1)} className="mt-1.5 px-1 text-[11.5px] text-muted hover:text-fg">
              Try again
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

/** A host repository roll can take: already connected (it's that repository), or one it can mirror. */
const offered = (r: HostRepo) => !!r.connected_repo || (!r.archived && r.can_push !== false);

/**
 * Any git remote by its URL, with a login when it isn't public. What it can't do is said before
 * anything is made: no merge requests or issues, and roll looks every minute.
 */
export function GitRemoteForm({
  onSubmit,
  submitLabel = "Continue",
  busyLabel = "Checking the remote…",
  url: fixedUrl,
  footer,
}: {
  onSubmit: (login: { url: string; username?: string; token?: string }) => Promise<void> | void;
  submitLabel?: string;
  busyLabel?: string;
  /** Reconnecting: the URL is the repository's, only the login is new. */
  url?: string;
  footer?: ReactNode;
}) {
  const [url, setUrl] = useState(fixedUrl ?? "");
  const [username, setUsername] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const problem = remoteUrlProblem(url);
  const ready = !!url.trim() && !problem;
  const submit = async () => {
    if (!ready || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit({ url: url.trim(), ...(username.trim() ? { username: username.trim() } : {}), ...(token ? { token } : {}) });
    } catch (err) {
      setError(message(err));
    }
    setBusy(false);
  };
  return (
    <div className="space-y-3" onKeyDown={enterSubmits(ready && !busy, () => void submit())}>
      {fixedUrl === undefined && (
        <>
          <Labelled label="Remote URL" hint={problem ? <span className="text-danger">{problem}</span> : undefined}>
            {(fieldId, described) => (
              <input
                id={fieldId}
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder="https://git.example.com/acme/app.git"
                inputMode="url"
                spellCheck={false}
                autoComplete="off"
                aria-describedby={[described, `${id}-what`].filter(Boolean).join(" ")}
                aria-invalid={!!problem}
                className={field}
              />
            )}
          </Labelled>
          <RemoteTerms id={`${id}-what`} />
        </>
      )}
      <div className="grid gap-3 sm:grid-cols-2">
        <Labelled label="Username (optional)">
          {(id) => <input id={id} value={username} onChange={(e) => setUsername(e.target.value)} placeholder="git" spellCheck={false} autoComplete="off" className={field} />}
        </Labelled>
        <TokenField label="Token or password (optional)" value={token} onChange={setToken} placeholder="Only if it isn't public" />
      </div>
      <p className="text-[11px] leading-snug text-pretty text-subtle">Sent as HTTP Basic. roll needs to push to the default branch, so give a login that can; it&apos;s kept sealed with the repository and never shown again.</p>
      {error && <Problem>{error}</Problem>}
      <div className="flex items-center gap-2">
        {footer}
        <span className="ml-auto" />
        <Submit busy={busy} disabled={!ready} busyLabel={busyLabel} onClick={() => void submit()}>
          {submitLabel}
        </Submit>
      </div>
    </div>
  );
}

/** What a plain remote gives and what it can't, in two lines. */
export function RemoteTerms({ id }: { id?: string }) {
  return (
    <div id={id} className="grid gap-1.5 rounded-lg border border-line-2 bg-raised px-2.5 py-2 text-[11.5px] leading-relaxed text-muted inset-shadow-highlight sm:grid-cols-2">
      <p>
        <span className="font-medium text-fg">Gives</span> its history, imported byte for byte, and every landing pushed back to its default branch.
      </p>
      <p>
        <span className="font-medium text-fg">Can&apos;t</span> bring merge requests or issues, and has no webhook: roll looks every minute.
      </p>
    </div>
  );
}
