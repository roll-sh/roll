import { Eye } from "lucide-react";
import { useState } from "react";
import type { Environment, Lasting, RevealRequest } from "@/lib/secrets-api";
import { dismissRevealAsk, useRevealAsk } from "@/lib/reveal-ask";
import { actorLabel } from "@/lib/secrets-people";
import { confirmAction } from "@/components/confirm-dialog";
import { usePeople } from "./people";
import { useSecrets } from "./secrets-page";
import { ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, stamp, useLoad } from "./ui";

/**
 * Reveal requests (docs/secrets.md, "Approved reveals"), where an environment makes a person's
 * reveals wait on another person's approval: ask for one, and approve or deny someone else's.
 * Shown above the change requests, beside the approvals that already render there.
 */
export function RevealRequests({ env }: { env: Environment }) {
  const { api, search } = useSecrets();
  const list = useLoad(() => api.revealRequests(env.slug), [api, env.slug]);
  // A refusal elsewhere (roll apps' `link`) names the folder and keys it read: asked filled in.
  const named = search.keys?.split(",").filter(Boolean);
  const [asking, setAsking] = useState(!!named?.length);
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
      {asking && <AskReveal env={env.slug} initial={{ path: search.path, keys: named }} onOpened={(r) => (changed(r), setAsking(false))} />}
      {shown.map((r) => (
        <RevealRow key={r.id} env={env} request={r} onChanged={changed} />
      ))}
    </section>
  );
}

/**
 * "Ask to reveal" for the latest reveal roll secrets refused with `reveal_approval_required` (or a
 * registration with `lasting_approval_required`), filled in from what was refused, until it's
 * asked or dismissed.
 */
export function RevealAskNote() {
  const { project } = useSecrets();
  const ask = useRevealAsk();
  const [asking, setAsking] = useState(false);
  if (!ask || ask.project !== project.id) return null;
  const what = ask.lasting ? `Making this ${ask.lasting.registration} is lasting access to ${ask.env}` : `Revealing ${ask.keys?.length ? ask.keys.join(", ") : "the values"} in ${ask.env}:${ask.path}`;
  return (
    <div role="status" className={`${card} rise mx-4 mt-3 space-y-2 p-3`}>
      <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
        <Eye className="size-3.5 text-muted" strokeWidth={1.5} />
        <span className="min-w-0 flex-1">{what}, which waits on another person's approval there.</span>
        <button type="button" className={button} onClick={() => setAsking((a) => !a)}>
          Ask to reveal
        </button>
        <button type="button" className={ghost} onClick={dismissRevealAsk}>
          Dismiss
        </button>
      </div>
      {asking && <AskReveal env={ask.env} initial={{ path: ask.path, keys: ask.keys, lasting: ask.lasting }} onOpened={() => (setAsking(false), dismissRevealAsk())} />}
    </div>
  );
}

function AskReveal({ env, initial, onOpened }: { env: string; initial?: { path?: string; keys?: string[]; lasting?: Lasting }; onOpened: (r: RevealRequest) => void }) {
  const { api } = useSecrets();
  const lasting = initial?.lasting;
  const [path, setPath] = useState(initial?.path ?? "/");
  const [keys, setKeys] = useState(initial?.keys?.join(", ") ?? "");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const named = keys
    .split(/[\s,]+/)
    .map((k) => k.trim())
    .filter(Boolean);
  const ask = async () => {
    setBusy(true);
    setError(null);
    try {
      onOpened(await api.openRevealRequest(env, lasting ? { kind: "lasting", lasting, reason } : { path, keys: named.length ? named : undefined, reason }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex flex-wrap items-end gap-2">
      {!lasting && (
        <>
          <label className="text-[11.5px] text-muted">
            Folder
            <input className={`${field} block w-28`} value={path} onChange={(e) => setPath(e.target.value)} />
          </label>
          <label className="text-[11.5px] text-muted">
            Keys (blank: every key)
            <input className={`${field} block w-56 font-mono`} value={keys} onChange={(e) => setKeys(e.target.value)} placeholder="DB_URL, STRIPE_KEY" />
          </label>
        </>
      )}
      <label className="min-w-48 flex-1 text-[11.5px] text-muted">
        Why
        <input className={`${field} block w-full`} value={reason} onChange={(e) => setReason(e.target.value)} placeholder="For whoever approves it" />
      </label>
      <button type="button" className={primary} disabled={busy || !reason.trim()} onClick={() => void ask()}>
        Ask
      </button>
      {!lasting && !named.length && <p className="w-full text-[11.5px] text-muted">Every key means {path || "/"} and every folder under it, for one reveal.</p>}
      {lasting && <p className="w-full text-[11.5px] text-muted">An approval lets you make exactly this {lasting.registration} once, within an hour; it keeps reading as you until it's removed.</p>}
      {error && (
        <span role="alert" className="w-full text-[11.5px] text-danger">
          {error}
        </span>
      )}
    </div>
  );
}

function RevealRow({ env, request: r, onChanged }: { env: Environment; request: RevealRequest; onChanged: (r: RevealRequest) => void }) {
  const { api, go } = useSecrets();
  const { dir, me } = usePeople();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const decide = async (verdict: "approve" | "deny" | "withdraw") => {
    // A held approval is what its change request applies with: withdrawing it blocks that.
    if (verdict === "withdraw" && r.held_by && !(await confirmAction(`Withdraw this approval? It's held for ${r.held_by}, which then can't be applied: its author asks for a new approval and opens the request again.`, { action: "Withdraw", danger: true }))) return;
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
  // Who asked, by name; through which token, when one asked.
  const person = actorLabel(r.person, dir, me);
  const through = r.by.startsWith("token:") ? actorLabel(r.by, dir, me) : null;
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line pt-2 text-[12.5px]">
      <span className="text-[11.5px] text-muted" title={[person.title, through?.title].filter(Boolean).join(" · ")}>
        {person.text}
        {through && ` · ${through.text}`}
      </span>
      <span className="min-w-0 flex-1 truncate" title={r.what}>
        {r.kind === "lasting" && <span className="text-muted">Lasting: </span>}
        <span className={r.kind === "lasting" ? "" : "font-mono"}>{r.what}</span>
        <span className="text-muted"> · {r.reason}</span>
      </span>
      {r.state === "approved" && r.held_by ? (
        <span className="text-accent">
          held for request{" "}
          <button type="button" className="font-mono underline-offset-2 hover:underline" onClick={() => go({ env: env.slug, tab: "requests", request: r.held_by })}>
            {r.held_by}
          </button>{" "}
          until {stamp(r.expires_at)}
        </span>
      ) : (
        <span className={r.state === "approved" ? "text-accent" : "text-muted"}>{r.state === "approved" ? (r.yours ? (r.kind === "lasting" ? "approved: make it once" : "approved: reveal it once") : "approved") : r.yours && r.state === "open" ? "waiting for another person" : r.state}</span>
      )}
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
      {r.may_withdraw && (
        <button type="button" className={dangerButton} disabled={busy} onClick={() => void decide("withdraw")} title={r.held_by ? `Take the approval back: ${r.held_by} can't be applied with it then` : "Take the approval back before it's used"}>
          Withdraw
        </button>
      )}
      {error && (
        <span role="alert" className="w-full text-[11.5px] text-danger">
          {error}
        </span>
      )}
    </div>
  );
}
