import { AlertTriangle, Eye } from "lucide-react";
import { useState } from "react";
import { dismissRevealAsk, lastingLine, type RevealAsk } from "@/lib/reveal-ask";
import { secretsApi } from "@/lib/secrets-api";
import { errorText } from "./previews-common";

const field = "rounded-lg border border-line-2 bg-canvas px-2.5 outline-none transition-colors focus:border-accent/60";

/**
 * What the preview rules wait on in roll secrets (docs/previews.md, "Secrets"): each rule that lets
 * trusted previews read an environment whose reveals wait on approval needs a lasting approval
 * for exactly it, from a save's 403 `lasting_approval_required` or its `lasting_needed`. Each is
 * shown as roll secrets will ask for it (its project and registration, warned when the project
 * isn't this page's: the refusal's body names it), with Ask, which opens the request there.
 */
export function LastingAsks({ page, asks }: { page: string; asks: RevealAsk[] }) {
  if (!asks.length) return null;
  return (
    <div role="status" className="space-y-2 rounded-lg border border-line-2 px-3 py-2.5">
      <p className="flex items-center gap-2 text-[13.5px]">
        <Eye className="size-3.5 shrink-0 text-muted" strokeWidth={1.5} />
        {asks.length === 1 ? "A rule waits" : `${asks.length} rules wait`} on a lasting approval in roll secrets. Trusted previews resolve as untrusted until one is approved and the rules are saved again.
      </p>
      {asks.map((a) => (
        <LastingAsk key={`${a.project}/${a.lasting?.environment}/${a.lasting?.name}`} page={page} ask={a} />
      ))}
    </div>
  );
}

function LastingAsk({ page, ask }: { page: string; ask: RevealAsk }) {
  const [asking, setAsking] = useState(false);
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [asked, setAsked] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const lasting = ask.lasting;
  if (!lasting) return null;
  const open = async () => {
    setBusy(true);
    setError(null);
    try {
      await secretsApi(ask.project).openRevealRequest(ask.env, { kind: "lasting", lasting, reason });
      setAsked(true);
      // The Secrets page would ask for it once more.
      dismissRevealAsk();
      setAsking(false);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-1.5 border-t border-line pt-2 text-[13px]">
      <div className="flex flex-wrap items-center gap-2">
        <span className="min-w-0 flex-1 break-words font-mono text-[13px]" title={`In project ${ask.project}`}>
          {lastingLine(lasting)}
        </span>
        {asked ? (
          <span className="text-accent">Asked: save the rules again once it's approved</span>
        ) : (
          <button type="button" onClick={() => setAsking((x) => !x)} className="h-7 rounded-lg border border-line-2 px-2.5 text-[13px] hover:bg-fg/[0.05]">
            Ask
          </button>
        )}
      </div>
      <p className="text-[13px] text-muted">
        In project <span className="font-mono">{ask.project}</span>, environment <span className="font-mono">{ask.env}</span>
      </p>
      {ask.project !== page && (
        <p className="flex items-center gap-1.5 text-[13px] text-danger">
          <AlertTriangle className="size-3.5 shrink-0" strokeWidth={1.5} />
          This names project {ask.project}, not this page's ({page}): ask only if that's the one you meant.
        </p>
      )}
      {asking && (
        <div className="flex flex-wrap items-end gap-2">
          <label className="min-w-48 flex-1 text-[13px] text-muted">
            Why
            <input className={`${field} block h-8 w-full`} value={reason} onChange={(e) => setReason(e.target.value)} placeholder="For whoever approves it" />
          </label>
          <button type="button" disabled={busy || !reason.trim()} onClick={() => void open()} className="h-8 rounded-lg bg-fg px-3 text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40">
            Ask
          </button>
        </div>
      )}
      {error && (
        <span role="alert" className="block text-[13px] text-danger">
          {error}
        </span>
      )}
    </div>
  );
}
