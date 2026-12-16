import { Eye } from "lucide-react";
import { useState } from "react";
import type { Environment, RevealRequest } from "@/lib/secrets-api";
import { useSecrets } from "./secrets-page";
import { ago, button, card, dangerButton, ErrorNote, errorText, field, primary, useLoad } from "./ui";

/**
 * Reveal requests (docs/secrets.md, "Approved reveals"), where an environment makes a person's
 * reveals wait on another person's approval: ask for one, and approve or deny someone else's.
 * Shown above the change requests, beside the approvals that already render there.
 */
export function RevealRequests({ env }: { env: Environment }) {
  const { api } = useSecrets();
  const list = useLoad(() => api.revealRequests(env.slug), [api, env.slug]);
  const [asking, setAsking] = useState(false);
  const changed = (next: RevealRequest) => list.set([next, ...(list.data ?? []).filter((r) => r.id !== next.id)]);
  const shown = (list.data ?? []).filter((r) => r.state === "open" || r.state === "approved");
  return (
    <section className={`${card} space-y-2 p-3`} aria-label="Reveal requests">
      <div className="flex items-center gap-2">
        <Eye className="size-3.5 text-muted" strokeWidth={1.5} />
        <b className="text-[12.5px] font-medium">Reveals wait on approval</b>
        <span className="text-[11.5px] text-subtle max-sm:hidden">Someone other than you approves each one; it's good for one reveal within an hour.</span>
        <button type="button" className={`${button} ml-auto`} onClick={() => setAsking((a) => !a)}>
          Ask to reveal
        </button>
      </div>
      <ErrorNote error={list.error} />
      {asking && <AskReveal env={env} onOpened={(r) => (changed(r), setAsking(false))} />}
      {shown.map((r) => (
        <RevealRow key={r.id} env={env} request={r} onChanged={changed} />
      ))}
    </section>
  );
}

function AskReveal({ env, onOpened }: { env: Environment; onOpened: (r: RevealRequest) => void }) {
  const { api } = useSecrets();
  const [path, setPath] = useState("/");
  const [keys, setKeys] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ask = async () => {
    setBusy(true);
    setError(null);
    try {
      const named = keys
        .split(/[\s,]+/)
        .map((k) => k.trim())
        .filter(Boolean);
      onOpened(await api.openRevealRequest(env.slug, { path, keys: named.length ? named : undefined, reason }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex flex-wrap items-end gap-2">
      <label className="text-[11.5px] text-muted">
        Folder
        <input className={`${field} block w-28`} value={path} onChange={(e) => setPath(e.target.value)} />
      </label>
      <label className="text-[11.5px] text-muted">
        Keys (blank: every key)
        <input className={`${field} block w-56 font-mono`} value={keys} onChange={(e) => setKeys(e.target.value)} placeholder="DB_URL, STRIPE_KEY" />
      </label>
      <label className="min-w-48 flex-1 text-[11.5px] text-muted">
        Why
        <input className={`${field} block w-full`} value={reason} onChange={(e) => setReason(e.target.value)} placeholder="For whoever approves it" />
      </label>
      <button type="button" className={primary} disabled={busy || !reason.trim()} onClick={() => void ask()}>
        Ask
      </button>
      {error && (
        <span role="alert" className="w-full text-[11.5px] text-danger">
          {error}
        </span>
      )}
    </div>
  );
}

function RevealRow({ env, request: r, onChanged }: { env: Environment; request: RevealRequest; onChanged: (r: RevealRequest) => void }) {
  const { api } = useSecrets();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const decide = async (verdict: "approve" | "deny") => {
    setBusy(true);
    setError(null);
    try {
      onChanged(await api.decideReveal(env.slug, r.id, verdict));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const what = r.keys?.length ? `${r.keys.join(", ")} in ${r.path}` : r.path === "/" ? "every key" : `every key in ${r.path}`;
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line pt-2 text-[12.5px]">
      <span className="font-mono text-[11.5px] text-muted">{r.yours ? "you" : r.person}</span>
      <span className="min-w-0 flex-1 truncate">
        <span className="font-mono">{what}</span>
        <span className="text-muted"> · {r.reason}</span>
      </span>
      <span className={r.state === "approved" ? "text-accent" : "text-muted"}>{r.state === "approved" ? (r.yours ? "approved: reveal it once" : "approved") : r.yours ? "waiting for another person" : r.state}</span>
      <span className="text-[11.5px] text-subtle">{ago(r.created_at)}</span>
      {r.may_decide && (
        <>
          <button type="button" className={button} disabled={busy} onClick={() => void decide("approve")}>
            Approve
          </button>
          <button type="button" className={dangerButton} disabled={busy} onClick={() => void decide("deny")}>
            Deny
          </button>
        </>
      )}
      {error && (
        <span role="alert" className="w-full text-[11.5px] text-danger">
          {error}
        </span>
      )}
    </div>
  );
}
