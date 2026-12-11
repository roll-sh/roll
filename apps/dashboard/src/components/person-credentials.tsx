import { useCallback, useEffect, useState } from "react";
import { ACTIVE_TOKENS, accessApi, type Grant, type PersonRevoked } from "@/lib/access-api";
import { Link } from "./link";

const btn = "flex h-7 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-colors hover:border-line-3 disabled:opacity-50";
const field = "h-8 rounded-lg border border-line-2 bg-canvas px-2.5 text-[12.5px] outline-none transition-colors focus:border-accent/60";
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const when = (ms: number) => new Date(ms).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What one of a person's credentials is, in People's words. */
const kindOf = (g: Grant) => (g.kind === "oauth" ? "connection" : g.client ? "machine client" : "token");

/** What a cut-off ended, as one sentence. */
export function endedText(e: PersonRevoked["ended"]): string {
  const parts = [plural(e.tokens, "token"), plural(e.connections, "connection"), plural(e.machine_clients, "machine client")];
  if (e.approvals) parts.push(plural(e.approvals, "pending approval"));
  if (e.sessions !== undefined) parts.push(plural(e.sessions, "session"));
  if (e.upstream_sign_ins) parts.push(plural(e.upstream_sign_ins, "sign-in to an MCP server", "sign-ins to MCP servers"));
  if (e.code_tokens) parts.push(plural(e.code_tokens, "roll code token"));
  if (e.machine_links) parts.push(plural(e.machine_links, "agent machine link"));
  if (e.chat_links) parts.push(plural(e.chat_links, "linked chat identity", "linked chat identities"));
  if (e.ssh_keys) parts.push(plural(e.ssh_keys, "SSH key"));
  if (e.apps_sessions) parts.push(plural(e.apps_sessions, "open shell or SSH connection", "open shells and SSH connections"));
  return `Ended ${parts.join(", ")}.`;
}

/** People (an admin's): one person's tokens, `roll login`s, MCP connections and machine clients,
 *  and cutting them off at once without turning their account off (docs/permissions.md, "Cutting
 *  a person off"). */
export function PersonCredentials({ user, name }: { user: string; name: string }) {
  const [list, setList] = useState<Grant[] | null>(null);
  // The server's page of their working ones; More follows `next` (a person may hold many).
  const [next, setNext] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [why, setWhy] = useState("");
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<PersonRevoked["ended"] | null>(null);
  const load = useCallback(
    () =>
      accessApi.tokensOf(user, { status: ACTIVE_TOKENS }).then(
        (p) => {
          setList(p.tokens);
          setNext(p.next);
        },
        (e) => setError(errorText(e)),
      ),
    [user],
  );
  useEffect(() => void load(), [load]);
  const more = (after: string) =>
    accessApi.tokensOf(user, { status: ACTIVE_TOKENS, after }).then(
      (p) => {
        setList((l) => [...(l ?? []), ...p.tokens]);
        setNext(p.next);
      },
      (e) => setError(errorText(e)),
    );
  const live = list ?? [];
  const count = `${live.length}${next ? "+" : ""}`;
  const revoke = () => {
    setBusy(true);
    setError(null);
    accessApi
      .revokePerson(user, why.trim())
      .then(
        (r) => {
          setDone(r.ended);
          setConfirming(false);
          setWhy("");
          return load();
        },
        (e) => setError(errorText(e)),
      )
      .finally(() => setBusy(false));
  };
  return (
    <div className="space-y-2 border-t border-line bg-canvas/40 px-4 py-3 text-[12px]">
      <p className="text-[11px] font-medium text-subtle">Tokens and connections{list ? ` · ${count} working` : ""}</p>
      {list && live.length === 0 && <p className="text-subtle">{name} has no working token, connection or machine client.</p>}
      {live.map((g) => (
        <div key={g.id} className="flex items-center gap-3 py-0.5">
          <Link href={`/dashboard/access/tokens/${encodeURIComponent(g.id)}`} className="min-w-0 flex-1 truncate hover:underline">
            {g.name}
          </Link>
          <span className="shrink-0 text-[11px] text-subtle">
            {kindOf(g)}
            {g.pending ? " · waiting for approval" : ""} · {g.last_used_at ? `last used ${when(g.last_used_at)}` : "never used"}
          </span>
        </div>
      ))}
      {next && (
        <button onClick={() => void more(next)} className={btn}>
          More
        </button>
      )}
      {done && (
        <p role="status" className="arrive text-muted">
          {endedText(done)}
        </p>
      )}
      {error && (
        <p role="alert" className="text-danger">
          {error}
        </p>
      )}
      {!confirming ? (
        <button onClick={() => setConfirming(true)} className={`${btn} text-danger`}>
          Sign out and revoke everything
        </button>
      ) : (
        <form
          className="arrive space-y-2 rounded-lg border border-danger/40 p-3"
          onSubmit={(e) => {
            e.preventDefault();
            revoke();
          }}
        >
          <p className="leading-relaxed text-muted">
            This ends at once, for {name}: {live.length === 1 && !next ? "their working token or connection" : `all ${count} of their working tokens and connections`} (refused on their next request, `roll login` and machine clients included), their pending approvals, their
            sessions on every device, their own sign-ins to MCP servers roll fronts, their roll code tokens and their agent machines&apos; links (the daemon and its data stay on the machine). Their account stays on, so they can sign in again; to keep them out, turn them off as well.
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <input value={why} onChange={(e) => setWhy(e.target.value)} required maxLength={300} placeholder="Why (on every revoked token)" aria-label="Why" className={`${field} min-w-48 flex-1`} />
            <button type="submit" disabled={busy || !why.trim()} className={`${btn} text-danger`}>
              Sign out and revoke
            </button>
            <button type="button" onClick={() => setConfirming(false)} className={btn}>
              Cancel
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
