import { Check, Copy, Plus } from "lucide-react";
import { useState } from "react";
import type { Ca, NewScepKey, ScepBinding } from "@/lib/secrets-api";
import { copySecret } from "@/lib/clipboard";
import { useSecrets } from "./secrets-page";
import { ago, button, dangerButton, ErrorNote, errorText, field, ghost, primary, useLoad } from "./ui";

const DOMAIN = /^(?!-)[a-z0-9-]{1,63}(\.(?!-)[a-z0-9-]{1,63})*$/;

/**
 * SCEP on a CA (docs/secrets.md, "SCEP"): its URL for an MDM's SCEP profile (Intune, Jamf, Apple's
 * payload), and its bindings, each a challenge shown once or a webhook that decides each challenge
 * (its signing secret shown once), revoked here. A fleet's one-time challenges are the CLI's and
 * the API's (`count`).
 */
export function Scep({ ca }: { ca: Ca }) {
  const { api } = useSecrets();
  const settings = useLoad(() => api.caScep(ca.id), [api, ca.id]);
  const [error, setError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [made, setMade] = useState<NewScepKey | null>(null);
  const [confirm, setConfirm] = useState<string | null>(null);
  const s = settings.data;
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  const revoke = (b: ScepBinding) =>
    api.revokeScepBinding(ca.id, b.id).then(
      () => (setConfirm(null), settings.reload()),
      (e) => (setConfirm(null), setError(errorText(e))),
    );
  return (
    <div className="rise basis-full space-y-2 pt-1">
      <ErrorNote error={error ?? settings.error} onDismiss={error ? () => setError(null) : undefined} />
      {s && (
        <>
          <div className="flex items-center gap-2 text-[11.5px]">
            <span className="w-16 shrink-0 text-subtle">SCEP URL</span>
            <span className="min-w-0 truncate font-mono text-fg">{s.url}</span>
            <CopyButton text={s.url} label="Copy the SCEP URL" />
          </div>
          {s.ra && (
            <p className="text-[11px] text-subtle" title="Devices encrypt their requests to this certificate, issued by the CA; roll makes a new one when the CA's certificate changes, and when it nears its end">
              RA certificate <span className="font-mono">{s.ra.serial.slice(0, 16)}…</span> until {day(s.ra.not_after)}
            </p>
          )}
          {made ? (
            <div className="space-y-2 rounded-lg border border-line-2 p-2.5 text-[11.5px]">
              <p className="text-muted">{made.challenge ? "Copy the challenge now: it isn't shown again. Put it and the URL in the MDM's SCEP profile." : "Copy the webhook's secret now: it isn't shown again. Each request's challenge is posted to your webhook, signed with it (X-Roll-Signature-256); the profile takes this binding's own URL."}</p>
              {[
                ["URL", made.url],
                made.challenge ? ["Challenge", made.challenge] : ["Secret", made.webhook_secret ?? ""],
              ].map(([what, value]) => (
                <div key={what} className="flex items-center gap-2">
                  <span className="w-16 text-subtle">{what}</span>
                  <span className="min-w-0 truncate font-mono text-fg">{value}</span>
                  <CopyButton text={value} label={`Copy the ${what.toLowerCase()}`} />
                </div>
              ))}
              <button className={ghost} onClick={() => setMade(null)}>
                Done
              </button>
            </div>
          ) : adding ? (
            <NewScepBinding ca={ca} onMade={(k) => (setAdding(false), setMade(k), settings.reload())} onCancel={() => setAdding(false)} />
          ) : (
            <button className={button} onClick={() => setAdding(true)}>
              <Plus className="size-3.5" /> New binding
            </button>
          )}
          {s.bindings.length > 0 && (
            <div className="divide-y divide-line rounded-lg border border-line">
              {s.bindings.map((b) => (
                <div key={b.id} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1.5 text-[11.5px]">
                  <span className="font-mono text-fg">{b.id}</span>
                  {b.label && <span className="text-muted">{b.label}</span>}
                  <span className="min-w-0 truncate font-mono text-[11px] text-subtle">{b.names ? b.names.join(", ") : "the CA's names"}</span>
                  <span className="font-mono text-subtle">
                    {b.uses}
                    {b.max_uses !== null && `/${b.max_uses}`} enrolled
                  </span>
                  {b.webhook && <span className="text-subtle">webhook {b.webhook}</span>}
                  {b.revoked_at ? (
                    <span className="ml-auto text-danger">revoked {day(b.revoked_at)}</span>
                  ) : (
                    <>
                      <span className="ml-auto text-subtle">{b.expires_at ? `until ${day(b.expires_at)}` : `made ${ago(b.created_at)}`}</span>
                      {confirm === b.id ? (
                        <span className="flex gap-1">
                          <button className={dangerButton} onClick={() => void revoke(b)}>
                            Revoke
                          </button>
                          <button className={ghost} onClick={() => setConfirm(null)}>
                            Keep
                          </button>
                        </span>
                      ) : (
                        <button className={`${ghost} h-6`} onClick={() => setConfirm(b.id)} title="Its next request, a renewal's too, is refused">
                          Revoke
                        </button>
                      )}
                    </>
                  )}
                </div>
              ))}
            </div>
          )}
          {s.total > s.bindings.length && <p className="text-[11px] text-subtle">The newest {s.bindings.length} of {s.total} bindings.</p>}
        </>
      )}
    </div>
  );
}

/** A new SCEP binding: a label, names (empty: the CA's), days, and either enrolments (one by default) or a webhook with its cap. */
function NewScepBinding({ ca, onMade, onCancel }: { ca: Ca; onMade: (k: NewScepKey) => void; onCancel: () => void }) {
  const { api } = useSecrets();
  const [label, setLabel] = useState("");
  const [names, setNames] = useState("");
  const [days, setDays] = useState("");
  const [uses, setUses] = useState("");
  const [webhook, setWebhook] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const list = names.split(",").map((n) => n.trim().toLowerCase()).filter(Boolean);
  const hook = webhook.trim();
  const ok = list.every((n) => DOMAIN.test(n) || /^[0-9a-f.:]+$/.test(n)) && (days === "" || (Number(days) >= 1 && Number(days) <= 3650)) && (uses === "" || (Number(uses) >= 1 && Number(uses) <= 100000)) && (hook === "" || hook.startsWith("https://"));
  const make = async () => {
    setBusy(true);
    setError(null);
    try {
      // A webhook decides each enrolment for a fleet: no cap unless one is given.
      const cap = uses ? { max_uses: Number(uses) } : hook ? { reusable: true } : {};
      onMade(await api.addScepBinding(ca.id, { label: label.trim() || undefined, names: list.length ? list : undefined, days: days ? Number(days) : undefined, webhook: hook || undefined, ...cap }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="flex flex-wrap items-end gap-2 rounded-lg border border-line-2 p-2.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok && !busy) void make();
      }}
    >
      <ErrorNote error={error} onDismiss={() => setError(null)} className="basis-full" />
      <label className="w-36">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Label</span>
        <input autoFocus value={label} onChange={(e) => setLabel(e.target.value)} placeholder="laptops" className={`${field} text-[12px]`} />
      </label>
      <label className="min-w-48 flex-1">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Names (comma-separated; empty: {ca.domains.join(", ")})</span>
        <input value={names} onChange={(e) => setNames(e.target.value)} placeholder={`devices.${ca.domains[0] ?? "corp.internal"}`} spellCheck={false} className={`${field} font-mono text-[12px]`} />
      </label>
      <label className="w-24">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Days</span>
        <input value={days} onChange={(e) => setDays(e.target.value.replace(/\D/g, ""))} placeholder="no end" inputMode="numeric" className={`${field} font-mono text-[12px]`} />
      </label>
      <label className="w-24">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Enrolments</span>
        <input value={uses} onChange={(e) => setUses(e.target.value.replace(/\D/g, ""))} placeholder={hook ? "no cap" : "1"} inputMode="numeric" title="A challenge enrols once unless you allow more" className={`${field} font-mono text-[12px]`} />
      </label>
      <label className="min-w-48 flex-1">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Webhook (optional: it decides each challenge)</span>
        <input value={webhook} onChange={(e) => setWebhook(e.target.value)} placeholder="https://scep-check.example.com/intune" spellCheck={false} className={`${field} font-mono text-[12px]`} />
      </label>
      <button type="submit" className={primary} disabled={!ok || busy}>
        {busy ? "Making it…" : "Make binding"}
      </button>
      <button type="button" className={ghost} onClick={onCancel}>
        Cancel
      </button>
    </form>
  );
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      className={ghost}
      aria-label={label}
      title={label}
      onClick={() => {
        void copySecret(text).catch(() => {});
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      }}
    >
      {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
    </button>
  );
}
