/**
 * Where else a repository is kept (`Repo.remote`, docs/code/hosts.md): one panel for every host,
 * GitHub's App included. It says which host and path, how the mirror is doing, whether the host
 * protects the default branch, how roll hears about the host, and, when the repository is
 * disconnected, how to connect it again (`PUT …/remote`).
 */

import { ArrowUpRight, CirclePause, PlugZap, RefreshCw, ShieldAlert, ShieldCheck, Unplug } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { codeApi, type HostConnection, type HostKind, type Remote, type Repo } from "@/lib/code-api";
import { formatCount } from "@/lib/redis-api";
import { connectionName, hears, HOSTS, hostOf, remoteHost } from "@/lib/hosts";
import { ago, Connecting } from "../ui";
import { field, GitRemoteForm, HostCredentials, Labelled, Problem, Submit, useConnections } from "./connect-host";
import { HostIcon } from "./host-mark";
import { MirrorDot, Sheet } from "./shared";

/** The mirror's state in words. */
export function mirrorWords(r: Remote): string {
  if (!r.connected) return "disconnected";
  switch (r.mirror.state) {
    case "ok":
      return "in sync";
    case "pending":
      return "pushing";
    case "error":
      return "failing";
    case "paused":
      return "paused";
    default:
      return r.mirror.state;
  }
}

/** The mirror as a dot and a word, with how far behind it is. */
export function MirrorState({ remote: r, compact = false }: { remote: Remote; compact?: boolean }) {
  return (
    <span className="inline-flex min-w-0 items-center gap-1.5">
      <MirrorDot state={r.connected ? r.mirror.state : "paused"} />
      <span className={!r.connected || r.mirror.state === "paused" || r.mirror.state === "error" ? "text-danger" : ""}>{compact && r.mirror.state === "ok" && r.connected ? "In sync" : mirrorWords(r)}</span>
      {r.mirror.behind > 0 && (
        <span className="font-mono text-[11px] text-subtle tabular-nums">
          {formatCount(r.mirror.behind)} to push
        </span>
      )}
    </span>
  );
}

/** Whether the host keeps the default branch to roll's pushes. */
export function Protection({ remote: r }: { remote: Remote }) {
  const v = r.default_branch_protected;
  if (v === true)
    return (
      <span className="inline-flex items-center gap-1.5">
        <ShieldCheck className="size-3.5 shrink-0 text-ok" strokeWidth={1.5} /> protected on {remoteHost(r)}
      </span>
    );
  if (v === false)
    return (
      <span className="inline-flex items-center gap-1.5 text-muted">
        <ShieldAlert className="size-3.5 shrink-0 text-subtle" strokeWidth={1.5} /> not protected
      </span>
    );
  return <span className="text-subtle">unknown</span>;
}

function Fact({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <div className="flex min-h-10 items-center justify-between gap-6 px-5 py-2">
      <dt className="shrink-0 text-subtle">{label}</dt>
      <dd className="flex min-w-0 items-center justify-end gap-1.5 truncate text-right">{children}</dd>
    </div>
  );
}

/** What's wrong with the link, said once at the top: disconnected, paused, or failing. */
function Trouble({ repo, remote: r, action }: { repo: Repo; remote: Remote; action?: ReactNode }) {
  const name = remoteHost(r);
  if (!r.connected)
    return (
      <Banner icon={<Unplug className="size-4" />} title={`Disconnected from ${name}`} action={action}>
        {r.mirror.error ? <>{capital(r.mirror.error)}. </> : null}
        It stays on roll and keeps landing. Nothing goes to {name}, and nothing comes from it, until it&apos;s connected again.
      </Banner>
    );
  if (r.mirror.state === "paused")
    return (
      <Banner icon={<CirclePause className="size-4" />} title={`Pushes to ${name} are paused`} action={action}>
        <span className="block font-mono text-[11.5px] break-words text-fg">{r.mirror.error ?? "The host and roll diverged."}</span>
        <span className="mt-1 block">
          roll stopped pushing <span className="font-mono">{repo.default_branch}</span> so nothing on {name} is overwritten. Merge on one side; roll goes on at its next look at {name}.
        </span>
      </Banner>
    );
  if (r.mirror.state === "error")
    return (
      <Banner icon={<RefreshCw className="size-4" />} title={`The last push to ${name} failed`} tone="muted" action={action}>
        <span className="block font-mono text-[11.5px] break-words text-fg">{r.mirror.error ?? "No reason given."}</span>
        <span className="mt-1 block">roll keeps trying; nothing is lost meanwhile.</span>
      </Banner>
    );
  return null;
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

function Banner({ icon, title, tone = "danger", action, children }: { icon: ReactNode; title: string; tone?: "danger" | "muted"; action?: ReactNode; children: ReactNode }) {
  return (
    <div role="status" className={`flex items-start gap-3 border-b px-5 py-3.5 ${tone === "danger" ? "border-danger/30 bg-danger/[0.06]" : "border-line bg-fg/[0.02]"}`}>
      <span className={`mt-0.5 shrink-0 ${tone === "danger" ? "text-danger" : "text-muted"}`}>{icon}</span>
      <div className="min-w-0 flex-1">
        <p className="text-[13px] font-medium">{title}</p>
        <div className="mt-1 text-[12px] leading-relaxed text-pretty text-muted">{children}</div>
        {action && <div className="mt-2.5">{action}</div>}
      </div>
    </div>
  );
}

/**
 * The Remote sheet on a repository's settings. Whoever manages the owner can reconnect it: through
 * another connection to the same host (a rotated token, another account), the one it has, or a
 * plain remote's new login. GitHub's App gets access back on GitHub.
 */
export function RemoteSheet({ repo, manage, onChanged }: { repo: Repo; manage: boolean; onChanged: (r: Repo) => void }) {
  const r = repo.remote;
  const [reconnecting, setReconnecting] = useState(false);
  if (!r)
    return (
      <Sheet title="Remote">
        <p className="px-5 py-4 text-[12.5px] leading-relaxed text-muted">
          Kept on roll only. Clone it from <span className="font-mono text-[12px] break-all text-fg">{repo.clone_url}</span>.
        </p>
      </Sheet>
    );
  const host = HOSTS[r.kind as HostKind];
  const name = remoteHost(r);
  const troubled = !r.connected || r.mirror.state === "paused";
  const action = !manage || reconnecting ? undefined : !r.connected ? (
    r.kind === "github" ? (
      <GithubAccess />
    ) : (
      <button type="button" onClick={() => setReconnecting(true)} className={solid}>
        <PlugZap className="size-3.5" /> Reconnect
      </button>
    )
  ) : r.mirror.state === "paused" ? (
    <CheckAgain repo={repo} name={name} onChanged={onChanged} />
  ) : undefined;
  return (
    <Sheet
      title="Remote"
      hint={`roll lands here and pushes every landing to ${name}.`}
      aside={
        manage && !troubled && !reconnecting && r.kind !== "github" ? (
          <button type="button" onClick={() => setReconnecting(true)} className="shrink-0 text-[12px] whitespace-nowrap text-muted transition-colors hover:text-fg">
            Change credentials
          </button>
        ) : undefined
      }
    >
      <Trouble repo={repo} remote={r} action={action} />
      {reconnecting && (
        <Reconnect
          repo={repo}
          remote={r}
          onDone={(updated) => {
            setReconnecting(false);
            onChanged(updated);
          }}
          onCancel={() => setReconnecting(false)}
        />
      )}
      <dl className="divide-y divide-line text-[12.5px]">
        <Fact label="Host">
          <HostIcon kind={r.kind} className="size-3.5 shrink-0" />
          <span className="truncate">{host ? host.short ?? host.name : r.kind}</span>
          <span className="truncate text-subtle">{hostOf(r.base_url)}</span>
        </Fact>
        <Fact label="Repository">
          <a href={r.web_url} target="_blank" rel="noreferrer" className="inline-flex min-w-0 items-center gap-1 text-accent hover:underline">
            <span className="truncate font-mono text-[12px]">{r.path}</span>
            <ArrowUpRight className="size-3.5 shrink-0" />
          </a>
        </Fact>
        <Fact label="Mirror">
          <MirrorState remote={r} />
          {r.mirror.last_push_at && <span className="text-subtle">· pushed {ago(r.mirror.last_push_at)}</span>}
        </Fact>
        <Fact label={<span className="font-mono text-[12px]">{repo.default_branch}</span>}>
          <Protection remote={r} />
        </Fact>
        <Fact label="Hears">
          {hears(r) === "webhook" ? (
            <span>{r.kind === "github" ? "the App's webhook" : "a webhook"}: at once</span>
          ) : (
            <span className="text-muted">polling every minute</span>
          )}
        </Fact>
        {host && r.kind !== "git" && (
          <Fact label="Brings in">
            <span className="text-muted">
              {host.change}s{host.issues ? " and issues" : ""}
            </span>
          </Fact>
        )}
        {r.catching_up && (
          <Fact label="Catching up">
            <span className="shimmer" title={r.catching_up}>
              still reading {host?.change ?? "merge request"}s{host?.issues ? " and issues" : ""}
            </span>
          </Fact>
        )}
        {r.kind === "github" && r.installation_id !== undefined && (
          <Fact label="Installation">
            <span className="font-mono text-[12px]">{r.installation_id}</span>
          </Fact>
        )}
      </dl>
      {r.connected && r.default_branch_protected === false && (
        <p className="border-t border-line px-5 py-3 text-[12px] leading-relaxed text-muted">
          Protect <span className="font-mono">{repo.default_branch}</span> on {name} so only roll{r.kind === "github" ? "'s App" : "'s token"} can push to it. Pushes made there are brought in,
          but they race roll&apos;s landings and can pause the mirror.
        </p>
      )}
    </Sheet>
  );
}

const solid = "inline-flex h-7 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-50";

/**
 * A paused mirror, once someone merged on one side: look at the host again now rather than at the
 * next push or reconcile (`PUT …/remote` with the connection it has). Still diverged, it pauses
 * again with the reason.
 */
function CheckAgain({ repo, name, onChanged }: { repo: Repo; name: string; onChanged: (r: Repo) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return (
    <div className="space-y-2">
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          setBusy(true);
          setError(null);
          try {
            onChanged(await codeApi.reconnectRepo(repo.full_name, {}));
          } catch (e) {
            setError(e instanceof Error ? e.message : String(e));
          }
          setBusy(false);
        }}
        className={solid}
      >
        <RefreshCw className={`size-3.5 ${busy ? "animate-spin motion-reduce:animate-none" : ""}`} /> {busy ? `Asking ${name}…` : "Check again"}
      </button>
      {error && <Problem>{error}</Problem>}
    </div>
  );
}

/** GitHub's App lost the repository: access comes back on GitHub, not here. */
function GithubAccess() {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    codeApi.github().then(
      (a) => live && setUrl(a.install_url),
      () => {},
    );
    return () => {
      live = false;
    };
  }, []);
  if (!url) return <span className="text-[12px] text-subtle">Give roll&apos;s GitHub App access to it again on GitHub.</span>;
  return (
    <a href={url} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 text-[12px] text-accent hover:underline">
      Give roll&apos;s App access on GitHub <ArrowUpRight className="size-3.5" />
    </a>
  );
}

const NEW = "+new";

/**
 * Connecting a repository again. A host's repository goes through one of the owner's connections
 * to that host (or a new one made here); a plain remote takes a new login.
 */
function Reconnect({ repo, remote: r, onDone, onCancel }: { repo: Repo; remote: Remote; onDone: (r: Repo) => void; onCancel: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const cancel = (
    <button type="button" onClick={onCancel} className="h-7 rounded-md px-2 text-[12px] text-muted hover:bg-fg/[0.05] hover:text-fg">
      Cancel
    </button>
  );
  const send = async (input: { connection?: string; username?: string; token?: string }) => {
    setBusy(true);
    setError(null);
    try {
      onDone(await codeApi.reconnectRepo(repo.full_name, input));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };
  return (
    <div className="rise border-b border-line bg-fg/[0.015] px-5 py-4">
      {r.kind === "git" ? (
        <>
          <p className="mb-3 text-[12px] leading-relaxed text-muted">
            A new login for <span className="font-mono text-fg">{r.clone_url}</span>. roll reads its branches with it before anything changes.
          </p>
          <GitRemoteForm url={r.clone_url} submitLabel="Reconnect" busyLabel="Reading the remote…" footer={cancel} onSubmit={(login) => send({ username: login.username, token: login.token })} />
        </>
      ) : (
        <ThroughConnection repo={repo} remote={r} busy={busy} error={error} cancel={cancel} onSend={(connection) => void send(connection === r.connection ? {} : { connection })} />
      )}
    </div>
  );
}

function ThroughConnection({
  repo,
  remote: r,
  busy,
  error,
  cancel,
  onSend,
}: {
  repo: Repo;
  remote: Remote;
  busy: boolean;
  error: string | null;
  cancel: ReactNode;
  onSend: (connection: string) => void;
}) {
  const kind = r.kind as Exclude<HostKind, "github" | "git">;
  const { connections } = useConnections(repo.owner);
  const same = (connections ?? []).filter((c) => c.kind === kind);
  const [chosen, setChosen] = useState<string | null>(null);
  const current = same.find((c) => c.id === r.connection)?.id;
  const pick: string = chosen ?? current ?? same[0]?.id ?? NEW;
  const [made, setMade] = useState<HostConnection | null>(null);
  if (connections === null) return <Connecting shape="lines" rows={2} label={`Reading ${repo.owner}'s connections…`} />;
  if (pick === NEW && !made)
    return (
      <div>
        <p className="mb-3 text-[12px] leading-relaxed text-muted">
          A new connection to {HOSTS[kind].name}. The token must reach <span className="font-mono text-fg">{r.path}</span>.
        </p>
        {same.length > 0 && (
          <button type="button" onClick={() => setChosen(same[0].id)} className="mb-3 text-[12px] text-accent hover:underline">
            Use one of {repo.owner}&apos;s connections instead
          </button>
        )}
        <HostCredentials
          owner={repo.owner}
          kind={kind}
          base={r.base_url}
          footer={cancel}
          onConnected={(c) => {
            setMade(c);
            onSend(c.id);
          }}
        />
        {error && (
          <div className="mt-3">
            <Problem>{error}</Problem>
          </div>
        )}
      </div>
    );
  return (
    <div className="space-y-3">
      <Labelled label="Through" hint="roll checks that the host shows the repository through it before anything changes.">
        {(id, described) => (
          <select id={id} aria-describedby={described} value={made?.id ?? pick} onChange={(e) => (setMade(null), setChosen(e.target.value))} className={field} disabled={!!made}>
            {made && <option value={made.id}>{connectionName({ ...made, repos: [] })}</option>}
            {same.map((c) => (
              <option key={c.id} value={c.id}>
                {connectionName(c)}
                {c.id === r.connection ? " (the one it has)" : ""}
              </option>
            ))}
            <option value={NEW}>A new connection…</option>
          </select>
        )}
      </Labelled>
      {error && <Problem>{error}</Problem>}
      <div className="flex items-center gap-2">
        {cancel}
        <span className="ml-auto" />
        <Submit busy={busy} disabled={false} busyLabel={`Asking ${remoteHost(r)}…`} onClick={() => onSend(made?.id ?? pick)}>
          Reconnect
        </Submit>
      </div>
    </div>
  );
}

/** The overview rail's rows: where it's kept, the mirror, the default branch, and trouble as one line. */
export function RemoteRows({ repo, Row, onSettings }: { repo: Repo; Row: (p: { label: string; children: ReactNode }) => ReactNode; onSettings: () => void }) {
  const r = repo.remote;
  if (!r) return <Row label="Kept">On roll</Row>;
  return (
    <>
      <Row label={remoteHost(r)}>
        <a href={r.web_url} target="_blank" rel="noreferrer" className="flex min-w-0 items-center gap-1.5 hover:underline">
          <HostIcon kind={r.kind} className="size-3.5 shrink-0" />
          <span className="truncate">{r.path}</span>
          <ArrowUpRight className="size-3.5 shrink-0 text-subtle" />
        </a>
      </Row>
      <Row label="Mirror">
        {!r.connected || r.mirror.state === "paused" || r.mirror.state === "error" ? (
          <button type="button" onClick={onSettings} className="flex min-w-0 items-center gap-1.5 hover:underline">
            <MirrorState remote={r} compact />
          </button>
        ) : (
          <MirrorState remote={r} compact />
        )}
      </Row>
      <Row label={repo.default_branch}>
        <Protection remote={r} />
      </Row>
    </>
  );
}
