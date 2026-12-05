import { Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { Link } from "@/components/link";
import { codeApi, type HostConnection, type HostKind } from "@/lib/code-api";
import { connectionWhere, HOST_ORDER, HOSTS, hostName } from "@/lib/hosts";
import { ago, btn, Connecting, danger, Panel } from "../ui";
import { HostCredentials, Problem, useConnections, useHostKinds } from "./connect-host";
import { HostIcon } from "./host-mark";

type TokenHost = Exclude<HostKind, "github" | "git">;

/** The account a connection acts as, in the host's terms, when it has one to say. */
function account(c: HostConnection): string | null {
  if (c.kind === "bitbucket") return c.username ? `API token of ${c.username}` : "access token";
  if (c.kind === "gitlab") return c.scheme === "oauth" ? "OAuth token" : "access token";
  if (c.kind === "azure") return c.scheme === "entra" ? "Entra token" : "personal access token";
  return "access token";
}

/**
 * An owner's connections to git hosts (docs/code/hosts.md, "Connections"): which hosts, as whom,
 * and the repositories each keeps connected. Adding one checks its token with the host; removing
 * one forgets the token and leaves its repositories on roll, disconnected, until each is connected
 * again. Only someone who manages the owner sees this.
 */
export function HostConnections({ owner }: { owner: string }) {
  const { connections, error: loadError, reload } = useConnections(owner);
  const kinds = useHostKinds();
  const [adding, setAdding] = useState<TokenHost | "choose" | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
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
                onConnected={() => {
                  setAdding(null);
                  reload();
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
                    <span className="font-medium">{c.label || hostName(c.kind)}</span>
                    <span className="font-mono text-[12px] text-muted">{connectionWhere(c)}</span>
                  </p>
                  <p className="mt-0.5 text-[11.5px] text-subtle">
                    {account(c)}
                    {c.created_by ? ` · added by ${c.created_by}` : ""} · {ago(c.created_at)} · <span className="font-mono">{c.id}</span>
                  </p>
                  <div className="mt-2 flex flex-wrap items-center gap-1.5">
                    {c.repos.length === 0 ? (
                      <span className="text-[11.5px] text-subtle">No repository connected through it yet.</span>
                    ) : (
                      c.repos.map((full) => (
                        <Link key={full} href={`/dashboard/code/${full}`} className="rounded-md border border-line-2 px-1.5 py-0.5 font-mono text-[11px] text-muted transition-colors hover:border-line-3 hover:text-fg">
                          {full}
                        </Link>
                      ))
                    )}
                  </div>
                </div>
                {removing !== c.id && (
                  <button type="button" onClick={() => setRemoving(c.id)} aria-label={`Remove ${hostName(c.kind)} · ${connectionWhere(c)}`} className="grid size-7 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.05] hover:text-danger">
                    <Trash2 className="size-3.5" />
                  </button>
                )}
              </div>
              {removing === c.id && (
                <div className="rise mt-3 rounded-lg border border-danger/40 bg-danger/5 p-3.5 text-[12.5px] leading-relaxed text-muted">
                  <p>
                    roll forgets the token.{" "}
                    {c.repos.length > 0 ? (
                      <>
                        {c.repos.length === 1 ? "Its repository stays" : `Its ${c.repos.length} repositories stay`} on roll and keep landing, but disconnected from {hostName(c.kind)}: nothing is pushed
                        there or read from there until {c.repos.length === 1 ? "it's" : "each is"} reconnected through another connection.
                      </>
                    ) : (
                      "No repository uses it."
                    )}{" "}
                    roll&apos;s webhooks stay on {hostName(c.kind)} until you delete them there.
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
