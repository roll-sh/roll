import { Check, Copy, KeyRound, LockKeyhole, Network } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { MarkLogo, useMarkBusy } from "@/components/mark-state";
import { copyPlain, copySecret } from "@/lib/clipboard";
import { claimGatewayKey, connectCommand, type ClaimResult, type GuestKey } from "@/lib/gateway-connect";

const primary = "inline-flex h-9 items-center justify-center gap-2 rounded-lg bg-fg px-4 text-[13px] font-medium text-bg transition-opacity hover:opacity-85 disabled:opacity-50";
const quiet = "inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-panel px-2.5 text-[12.5px] font-medium transition-colors hover:bg-panel-2";

/** A secret is shown just until Done or leaving the page. A preview never contacts the relay. */
export function GatewayClaimPage({ owner }: { owner: string }) {
  const [token, setToken] = useState<string | null>(null);
  const [state, setState] = useState<ClaimResult | { status: "loading" | "ready" | "busy" | "missing" | "done" }>({ status: "loading" });
  const attempt = useRef(0);
  useEffect(() => {
    const read = () => {
      attempt.current++;
      const key = location.hash.slice(1);
      const valid = /^[a-z0-9-]{1,39}$/.test(owner) && /^rgl_[a-z2-7]{40}$/.test(key);
      setToken(valid ? key : null);
      setState({ status: valid ? "ready" : "missing" });
    };
    const leave = () => {
      attempt.current++;
      setToken(null);
      setState({ status: "done" });
    };
    const restore = (event: PageTransitionEvent) => {
      // Coming back before claiming should still work. A spent link has no fragment to restore.
      if (event.persisted && location.hash) read();
    };
    read();
    window.addEventListener("hashchange", read);
    window.addEventListener("pagehide", leave);
    window.addEventListener("pageshow", restore);
    return () => {
      attempt.current++;
      window.removeEventListener("hashchange", read);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("pageshow", restore);
    };
  }, [owner]);
  const busy = state.status === "busy";
  useMarkBusy(busy);
  const claim = async () => {
    if (!token || busy) return;
    const current = ++attempt.current;
    setState({ status: "busy" });
    const result = await claimGatewayKey(owner, token).catch(() => ({ status: "retry" as const }));
    if (current !== attempt.current) return;
    if (result.status !== "retry") {
      setToken(null);
      history.replaceState(history.state, "", location.pathname);
    }
    setState(result);
  };

  const closed = state.status === "gone" || state.status === "unreadable" || state.status === "missing";
  const claimed = state.status === "claimed";
  const done = state.status === "done";
  const Icon = closed ? LockKeyhole : done ? Check : claimed ? KeyRound : Network;
  return (
    <main className="mx-auto w-full max-w-[556px] px-5 pt-[clamp(2rem,12vh,8rem)] pb-12">
      <div className="mb-9 flex items-center gap-3">
        <MarkLogo size={20} />
        <span className="h-4 w-px bg-line-2" />
        <span className="text-[13px] text-muted">Model gateway</span>
      </div>
      <section className="rounded-xl border border-line-2 bg-panel p-5 sm:p-7" aria-live="polite">
        <div className="mb-5 grid size-10 place-items-center rounded-xl border border-line-2 bg-panel-2">
          <Icon className="size-5" strokeWidth={1.5} aria-hidden />
        </div>
        <h1 className="text-[25px] leading-tight font-semibold tracking-[-0.045em]">
          {closed ? "This link can’t be used" : done ? "Key hidden" : claimed ? "Your key is ready" : "Get your gateway key"}
        </h1>
        {closed ? (
          <p className="mt-3 text-[14px] leading-relaxed text-muted">
            {state.status === "missing" ? "The link is incomplete. Ask the sender for the full link, including the part after #."
              : state.status === "unreadable" ? "This browser couldn’t open the key. Ask the sender to revoke it and share a new link."
              : "The link was already used, expired, or revoked. Ask the sender for a new one."}
          </p>
        ) : done ? (
          <p className="mt-3 text-[14px] leading-relaxed text-muted">This page no longer holds the key. You can close this tab.</p>
        ) : state.status === "claimed" ? (
          <Setup access={state.access} onDone={() => setState({ status: "done" })} />
        ) : (
          <>
            <p className="mt-3 text-[14px] leading-relaxed text-muted">
              <strong className="font-medium break-all text-fg">@{owner}</strong> shared model access with you. Claim a key for your own tools without a roll account.
            </p>
            <p className="mt-5 border-t border-line pt-5 text-[13px] leading-relaxed text-muted">
              Only connect if you trust this gateway. Its managers can see usage and may log your prompts and replies.
            </p>
            <button type="button" className={`${primary} mt-6 w-full`} disabled={busy || !token} onClick={() => void claim()}>
              {busy ? "Getting your key…" : state.status === "retry" ? "Try again" : "Get my key"}
            </button>
            {state.status === "retry" ? (
              <p role="alert" className="mt-3 text-[13px] text-danger">The gateway couldn’t be reached or is still processing the link. Try again shortly, or ask the sender to check the gateway.</p>
            ) : (
              <p className="mt-3 text-center text-[12px] text-subtle">This link works once. Be ready to save your key.</p>
            )}
          </>
        )}
      </section>
    </main>
  );
}

function Setup({ access, onDone }: { access: GuestKey; onDone: () => void }) {
  const { url, key, limits } = access;
  const summary = [
    limits.models?.length ? limits.models.join(", ") : "Every model",
    limits.daily_tokens ? `${limits.daily_tokens.toLocaleString()} tokens a day` : null,
    limits.expires_at ? `Until ${new Date(limits.expires_at).toLocaleString()}` : null,
  ].filter(Boolean);
  return (
    <div className="mt-3 space-y-5">
      <p className="text-[14px] leading-relaxed text-muted">Save your key now. You can’t reopen this link.</p>
      <Value label="Your key" text={key} secret />
      <Value label="Gateway URL" text={url} />
      <p className="text-[12.5px] break-words text-muted">{summary.join(" · ")}</p>
      <div className="space-y-2.5 border-t border-line pt-5">
        <Value label="Set up with the roll CLI" text={connectCommand(url)} />
        <p className="text-[12.5px] leading-relaxed text-muted">Run the command in your terminal, then paste your key when prompted. It sets up Claude Code, Codex, and opencode.</p>
      </div>
      <button type="button" onClick={onDone} className={`${quiet} w-full justify-center`}>Done and hide key</button>
    </div>
  );
}

function Value({ label, text, secret }: { label: string; text: string; secret?: boolean }) {
  const [status, setStatus] = useState<"copied" | "failed" | null>(null);
  const copy = async () => {
    try {
      await (secret ? copySecret(text) : copyPlain(text));
      setStatus("copied");
      setTimeout(() => setStatus(null), 1800);
    } catch {
      setStatus("failed");
    }
  };
  return (
    <div>
      <p className="mb-1.5 text-[12px] font-medium text-muted">{label}</p>
      <div className="flex items-center gap-3 rounded-lg border border-line-2 bg-bg px-3 py-2.5">
        <code className="min-w-0 flex-1 font-mono text-[12.5px] leading-relaxed break-all select-all">{text}</code>
        <button type="button" aria-label={`Copy ${label.toLowerCase()}`} onClick={() => void copy()} className={quiet}>
          {status === "copied" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
          {status === "copied" ? "Copied" : "Copy"}
        </button>
      </div>
      {status === "failed" && <p className="mt-1 text-[12px] text-danger" role="alert">Select and copy the text manually.</p>}
    </div>
  );
}
