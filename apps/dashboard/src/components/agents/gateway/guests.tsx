import { Check, ChevronRight, Copy, KeyRound, Link2, Share2 } from "lucide-react";
import { useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import type { GatewayLink, GatewayLinksApi } from "@/lib/agents-gateway-api";
import { GATEWAY_LIMITS, type KeyLimits } from "@/lib/agents-api";
import { copySecret } from "@/lib/clipboard";
import { guestLink } from "@/lib/gateway-connect";
import { Dialog } from "../ui/dialog";
import { useAgents } from "../use-agents";
import { limitsWords, useKeyDetails, useLimitFields } from "./keys";
import type { GatewayView } from "./popup";
import { Labeled, message, primaryBtn, Problem, smallBtn, textBtn, usePoll, useVisible } from "./shared";

const when = (at: number) => new Date(at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });

export function GuestAccess({ view }: { view: GatewayView }) {
  const { services, owner } = useAgents();
  const api = services?.gateway?.guestLinks;
  return api && view.plan ? <Guests key={owner} api={api} owner={owner} view={view} /> : null;
}

function Guests({ api, owner, view }: { api: GatewayLinksApi; owner: string; view: GatewayView }) {
  const [links, setLinks] = useState<GatewayLink[]>([]);
  const [problem, setProblem] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<string | null>(null);
  const [dialog, setDialog] = useState({ n: 0, open: false });
  const { openLimits, limitsDialog } = useKeyDetails(view);
  const panel = useRef<HTMLElement>(null);
  const revision = useRef(0);
  const reload = async () => {
    const read = ++revision.current;
    try {
      const current = await api.list(owner);
      if (read === revision.current) {
        setLinks(current);
        setProblem(null);
      }
    } catch (e) {
      if (read === revision.current) setProblem(message(e));
    }
  };
  usePoll(useVisible(panel), links.some((l) => !l.client_id) ? 4_000 : 15_000, reload);
  const revoke = async (link: GatewayLink, name: string) => {
    const question = link.client_id ? `Revoke ${name}’s gateway key? Their next request will be refused.` : `Revoke ${name}’s link? If they just claimed it, their key will stop working too.`;
    if (!(await confirmAction(question, { action: "Revoke", keep: "Keep it" }))) return;
    setRevoking(link.id);
    try {
      await api.revoke(owner, link.id);
      revision.current++;
      setLinks((all) => all.filter((l) => l.id !== link.id));
      setProblem(null);
    } catch (e) {
      setProblem(message(e));
    } finally {
      setRevoking(null);
    }
  };
  const clients = view.info?.clients ?? [];
  const plan = view.plan!;
  return (
    <section ref={panel} aria-label="Guest access" className="space-y-3 border-b border-line px-3.5 py-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="min-w-48 flex-1">
          <h3 className="text-[13px] font-medium">Guest access</h3>
          <p className="mt-1 text-[12.5px] text-muted">Share a one-time link for a personal gateway key. No roll account or team invite needed.</p>
        </div>
        <button type="button" className={primaryBtn} onClick={() => setDialog((d) => ({ n: d.n + 1, open: true }))}>
          <Link2 className="size-3.5" /> Create link
        </button>
      </div>
      {links.length > 0 && (
        <ul className="divide-y divide-line rounded-lg border border-line-2" aria-label="Guests">
          {links.map((link) => {
            const client = link.client_id ? clients.find((c) => c.id === link.client_id) : undefined;
            const name = client?.name ?? link.name;
            const Icon = link.client_id ? KeyRound : Link2;
            const status = link.client_id
              ? ["Claimed", client?.last4 && `key …${client.last4}`, ...limitsWords(client?.limits)].filter(Boolean).join(" · ")
              : `Pending · Claim by ${when(link.expires_at)}`;
            return (
              <li key={link.id} className="flex items-center gap-3 px-3 py-2.5">
                <Icon className="size-4 shrink-0 text-muted" aria-hidden />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-[13px]">{name}</span>
                  <span className="block text-[12px] break-words text-subtle">{status}</span>
                </span>
                {client && (
                  <button type="button" className={smallBtn} onClick={() => openLimits(client)} aria-label={`Limits for ${name}`}>
                    Limits
                  </button>
                )}
                <button type="button" disabled={!!revoking} className={`${textBtn} hover:text-danger`} onClick={() => void revoke(link, name)} aria-label={`Revoke access for ${name}`}>
                  {revoking === link.id ? "Revoking…" : "Revoke"}
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {limitsDialog}
      {links.length > 0 && !plan.public?.on && <p className="text-[12px] text-muted">Guest access is paused while the public address is off.</p>}
      {problem && <Problem>{problem}</Problem>}
      <GuestDialog
        key={dialog.n}
        open={dialog.open}
        onClose={() => setDialog((d) => ({ ...d, open: false }))}
        defaults={plan.member_limits}
        enabled={!!plan.public?.on}
        create={async (name, limits) => {
          const enable = !plan.public?.on;
          const { token, link } = await api.create(owner, { name, limits, ...(enable && { enable_public: true }) });
          if (enable) void view.reload();
          // A list read already on its way mustn't make the new link disappear.
          revision.current++;
          setLinks((all) => [link, ...all.filter((l) => l.id !== link.id)]);
          setProblem(null);
          return { url: guestLink(window.location.origin, owner, token), link };
        }}
      />
    </section>
  );
}

type Made = { url: string; link: GatewayLink };

function GuestDialog({ open, onClose, defaults, enabled, create }: {
  open: boolean;
  onClose: () => void;
  defaults?: KeyLimits;
  enabled: boolean;
  create: (name: string, limits: KeyLimits) => Promise<Made>;
}) {
  const [name, setName] = useState("");
  const limits = useLimitFields({ ...defaults, per_person: false });
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [made, setMade] = useState<Made | null>(null);
  const [copied, setCopied] = useState(false);
  const submit = async () => {
    if (busy || !name.trim()) return;
    if (new TextEncoder().encode(name.trim()).length > GATEWAY_LIMITS.name) return setProblem("Use a shorter guest name.");
    const value = limits.read();
    if (typeof value === "string") return setProblem(value);
    if (value.expires_at !== undefined && !(value.expires_at > Date.now())) return setProblem("Choose a future end date for the key.");
    setBusy(true);
    setProblem(null);
    try {
      setMade(await create(name.trim(), value));
    } catch (e) {
      setProblem(message(e));
    } finally {
      setBusy(false);
    }
  };

  if (made) {
    const copy = async () => {
      try {
        await copySecret(made.url);
        setCopied(true);
        setProblem(null);
      } catch {
        setProblem("Select the link and copy it manually.");
      }
    };
    return (
      <Dialog
        open={open}
        title={`Link for ${made.link.name}`}
        lead="Send it privately by email or chat. The first person to claim it gets the key."
        onClose={onClose}
        onExited={() => setMade(null)}
        footer={
          <>
            <button type="button" onClick={onClose} className={`${textBtn} mr-auto`}>Done</button>
            {typeof navigator.share === "function" && (
              <button type="button" className={smallBtn} onClick={() => void navigator.share({ title: "Your model gateway key", url: made.url }).catch((e) => {
                if (e?.name !== "AbortError") setProblem("Sharing is unavailable. Copy the link instead.");
              })}>
                <Share2 className="size-3.5" /> Share
              </button>
            )}
            <button type="button" className={primaryBtn} onClick={() => void copy()}>
              {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />} {copied ? "Copied" : "Copy link"}
            </button>
          </>
        }
      >
        <div className="space-y-3">
          <div className="rounded-lg border border-line-2 bg-canvas px-3 py-2.5 font-mono text-[12.5px] leading-relaxed break-all select-all">{made.url}</div>
          <p className="text-[12px] text-muted">Copy before closing. This link is shown once and expires {when(made.link.expires_at)}.</p>
          {problem && <Problem>{problem}</Problem>}
        </div>
      </Dialog>
    );
  }
  const value = limits.read();
  const summary = typeof value === "string" ? "Check the limits" : [
    value.models?.length ? value.models.join(", ") : "Every model",
    value.daily_tokens ? `${value.daily_tokens.toLocaleString()} tokens a day` : "No daily cap",
    value.expires_at ? `Until ${when(value.expires_at)}` : "No end date",
  ].join(" · ");
  return (
    <Dialog
      open={open}
      onClose={onClose}
      busy={busy}
      title="Create a guest link"
      lead="One person can claim a key within 24 hours. They can use the gateway’s models without joining your team."
      footer={
        <>
          <button type="button" className={textBtn} disabled={busy} onClick={onClose}>Cancel</button>
          <button type="submit" form="new-gateway-link" className={primaryBtn} disabled={busy || !name.trim()}>
            {busy ? "Creating…" : enabled ? "Create link" : "Turn on and create link"}
          </button>
        </>
      }
    >
      <form id="new-gateway-link" className="space-y-4" onSubmit={(e) => { e.preventDefault(); void submit(); }}>
        <Labeled label="Guest name" hint="Use a name you’ll recognize in usage reports. You send the link yourself.">
          <input autoFocus className="h-9 w-full rounded-lg border border-line-2 bg-canvas px-3 text-[13px] outline-none placeholder:text-subtle focus:border-accent/60" aria-label="Guest name" value={name} onChange={(e) => setName(e.target.value)} maxLength={GATEWAY_LIMITS.name} placeholder="Alex" />
        </Labeled>
        <details className="group rounded-xl border border-line-2">
          <summary className="flex cursor-pointer list-none items-center gap-2.5 px-3 py-2.5 [&::-webkit-details-marker]:hidden">
            <span className="min-w-0 flex-1">
              <span className="block text-[13px] font-medium">Key limits</span>
              <span className="mt-0.5 block text-[12px] break-words text-muted">{summary}</span>
            </span>
            <ChevronRight className="size-4 text-subtle transition-transform group-open:rotate-90 motion-reduce:transition-none" />
          </summary>
          <div className="space-y-3 border-t border-line p-3">{limits.fields}</div>
        </details>
        {!enabled && <p className="text-[12.5px] leading-relaxed text-muted">This turns on the gateway’s public address. A key is still required, and existing keys will work again.</p>}
        {problem && <Problem>{problem}</Problem>}
      </form>
    </Dialog>
  );
}
