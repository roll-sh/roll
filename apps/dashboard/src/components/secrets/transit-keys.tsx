import { Archive, Check, KeySquare, Plus, RotateCw, Signature, Trash2 } from "lucide-react";
import { useState } from "react";
import { Dialog } from "../agents/ui/dialog";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, Section, sized, until, useLoad } from "./ui";
import type { TransitKey, TransitKeyType } from "@/lib/secrets-api";
import { copyText } from "@/lib/clipboard";

/**
 * Encryption keys (docs/secrets.md, "Encryption keys"): encryption as a service. Apps encrypt and
 * decrypt through roll (`…/transit/{name}/encrypt`, `roll secrets transit encrypt`) and the key never
 * leaves it. Rotating adds a version new encryptions use; older ones keep decrypting.
 */
/** The schedules offered, in seconds (an hour at least, as Vault's; 0: only by hand). */
const ROTATE_EVERY: [number, string][] = [
  [0, "Rotates by hand"],
  [86_400, "Every day"],
  [7 * 86_400, "Every week"],
  [30 * 86_400, "Every 30 days"],
  [90 * 86_400, "Every 90 days"],
  [365 * 86_400, "Every year"],
];
/** A period as the picker says it, one set from the CLI too (`--auto-rotate 36h`). */
function rotateLabel(s: number): string {
  const known = ROTATE_EVERY.find(([v]) => v === s);
  if (known) return known[1];
  if (s % 86_400 === 0) return `Every ${s / 86_400} days`;
  if (s % 3600 === 0) return `Every ${s / 3600} hours`;
  return `Every ${Math.round(s / 60)} minutes`;
}

export function TransitKeys() {
  const { api, project } = useSecrets();
  const list = useLoad(() => api.transitKeys(), [api]);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [type, setType] = useState<TransitKeyType>("aes256-gcm96");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const [retiring, setRetiring] = useState<TransitKey | null>(null);
  const [deleting, setDeleting] = useState<TransitKey | null>(null);
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name);
  // The newest version's public key (PEM), for a service that checks `…/sign`'s signatures.
  const copyPublic = (key: string) =>
    run(`public:${key}`, async () => {
      const all = await api.transitPublicKeys(key);
      await copyText(all[all.length - 1]?.pem ?? "");
      setCopied(key);
      setTimeout(() => setCopied((c) => (c === key ? null : c)), 1500);
    });

  const run = async (what: string, f: () => Promise<unknown>) => {
    setBusy(what);
    setError(null);
    try {
      await f();
      list.reload();
      return true;
    } catch (e) {
      setError(errorText(e));
      return false;
    } finally {
      setBusy(null);
    }
  };

  return (
    <Section
      title="Encryption keys"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add a key
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">
        Encryption as a service: apps send data to <span className="font-mono break-all">POST /v1/secrets/projects/{project.id}/transit/NAME/encrypt</span> and keep the ciphertext; decrypting is a reveal, audited.
        The key never leaves roll. It also signs (<span className="font-mono">…/sign</span>: Ed25519, or RS256, PS256 and ES256 with an RSA or ECDSA key; services check with its public key) and makes HMACs for lookups over encrypted fields (<span className="font-mono">…/hmac</span>). Rotate to start a new version; older ciphertexts keep opening until you retire them.
      </p>
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      {adding && (
        <form
          className="rise mb-3 flex flex-wrap items-end gap-2 rounded-xl border border-line-2 bg-panel p-3"
          onSubmit={(e) => {
            e.preventDefault();
            if (ok && !busy) void run("add", () => api.addTransitKey(name, { type })).then((done) => done && (setAdding(false), setName("")));
          }}
        >
          <label className="w-56">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Name</span>
            <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="card-numbers" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="w-56">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Type</span>
            <select value={type} onChange={(e) => setType(e.target.value as TransitKeyType)} className={`${field} text-[12px]`}>
              <option value="aes256-gcm96">AES-256 (encrypt, Ed25519, HMAC)</option>
              <option value="rsa-2048">RSA 2048 (RS256, PS256, OAEP)</option>
              <option value="rsa-3072">RSA 3072</option>
              <option value="rsa-4096">RSA 4096</option>
              <option value="ecdsa-p256">ECDSA P-256 (ES256)</option>
            </select>
          </label>
          <button type="submit" className={primary} disabled={!ok || !!busy}>
            {busy === "add" ? "Making it…" : "Make key"}
          </button>
          <button type="button" className={ghost} onClick={() => setAdding(false)}>
            Cancel
          </button>
        </form>
      )}
      {list.data && list.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No encryption keys. Add one to encrypt data for an app without the app holding a key.</p>
      ) : (
        list.data && (
          <div className={`${card} divide-y divide-line`}>
            {list.data.map((k) => (
              <div key={k.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <KeySquare className="size-3.5 text-muted" />
                <span className="font-mono text-[12px]">{k.name}</span>
                <span className="font-mono text-[11px] text-subtle">
                  {k.type !== "aes256-gcm96" && `${k.type} · `}v{k.latest_version}
                  {k.min_decrypt_version > 1 && ` · decrypts from v${k.min_decrypt_version}`}
                  {k.auto_rotate_period > 0 && k.next_rotation && ` · rotates ${until(k.next_rotation)}`}
                </span>
                <span className="ml-auto text-[11px] text-subtle">
                  made {ago(k.created_at)} · <ActorMark who={k.created_by} />
                </span>
                <select
                  value={k.auto_rotate_period}
                  disabled={!!busy}
                  onChange={(e) => void run(k.name, () => api.setTransitAutoRotate(k.name, Number(e.target.value)))}
                  aria-label={`How often ${k.name} rotates`}
                  title="Rotate on a schedule: a period after its newest version (a hand rotation moves it on too); older versions keep decrypting"
                  className={`${sized} h-7 w-auto py-0 text-[11.5px]`}
                >
                  {[...new Set([...ROTATE_EVERY.map(([s]) => s), k.auto_rotate_period])].map((s) => (
                    <option key={s} value={s}>
                      {rotateLabel(s)}
                    </option>
                  ))}
                </select>
                <button className={ghost} disabled={!!busy} onClick={() => void copyPublic(k.name)} aria-label={`Copy ${k.name}'s public key`} title="Copy the public key (PEM) that checks this key's signatures">
                  {copied === k.name ? <Check className="size-3.5 text-ok" /> : <Signature className="size-3.5" />}
                </button>
                <button className={ghost} disabled={!!busy} onClick={() => void run(k.name, () => api.rotateTransitKey(k.name))} aria-label={`Rotate ${k.name}`} title="Rotate: new encryptions use a new version">
                  <RotateCw className={`size-3.5 ${busy === k.name ? "motion-safe:animate-spin" : ""}`} />
                </button>
                <button className={ghost} disabled={!!busy || k.latest_version < 2} onClick={() => setRetiring(k)} aria-label={`Retire ${k.name}'s older versions`} title={k.latest_version < 2 ? "One version: rotate first, then retire the older one" : "Retire older versions: they stop decrypting"}>
                  <Archive className="size-3.5" />
                </button>
                <button className={ghost} disabled={!!busy} onClick={() => setDeleting(k)} aria-label={`Delete ${k.name}`} title="Delete the key for good">
                  <Trash2 className="size-3.5" />
                </button>
              </div>
            ))}
          </div>
        )
      )}
      <RetireDialog k={retiring} onClose={() => setRetiring(null)} onDone={() => (setRetiring(null), list.reload())} />
      <DeleteDialog k={deleting} onClose={() => setDeleting(null)} onDone={() => (setDeleting(null), list.reload())} />
    </Section>
  );
}

/** Older versions stop decrypting and checking signatures (`PATCH …/transit/{name} {min_decrypt_version}`). */
function RetireDialog({ k, onClose, onDone }: { k: TransitKey | null; onClose: () => void; onDone: () => void }) {
  const { api } = useSecrets();
  const [min, setMin] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const chosen = min ?? (k ? Math.max(k.min_decrypt_version, k.latest_version) : 1);
  const run = async () => {
    if (!k) return;
    setBusy(true);
    setError(null);
    try {
      await api.retireTransitVersions(k.name, chosen);
      onDone();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={!!k}
      onClose={onClose}
      onExited={() => (setMin(null), setError(null))}
      busy={busy}
      title={k ? `Retire ${k.name}'s older versions?` : ""}
      lead="Ciphertexts made with a retired version stop opening, and its signatures and HMACs stop checking. Rewrap what you keep first (…/rewrap). Lowering it again brings them back: nothing is deleted."
      footer={
        <>
          <button className={ghost} onClick={onClose}>
            Cancel
          </button>
          <button className={primary} disabled={busy || !k || chosen === k.min_decrypt_version} onClick={run}>
            {busy ? "Saving…" : `Decrypt from v${chosen}`}
          </button>
        </>
      }
    >
      {k && (
        <label className="block">
          <span className="mb-1 block text-[11px] font-medium text-subtle">The oldest version that still decrypts</span>
          <select value={chosen} onChange={(e) => setMin(Number(e.target.value))} className={`${field} font-mono text-[12px]`}>
            {k.versions.map((v) => (
              <option key={v.version} value={v.version}>
                v{v.version}
                {v.version === k.latest_version ? " (newest)" : ""}
                {v.version === k.min_decrypt_version ? " (now)" : ""}
              </option>
            ))}
          </select>
        </label>
      )}
      <ErrorNote error={error} className="mt-2" />
    </Dialog>
  );
}

/** Deletes a key for good, its name typed to confirm (`DELETE …/transit/{name}?confirm=`). */
function DeleteDialog({ k, onClose, onDone }: { k: TransitKey | null; onClose: () => void; onDone: () => void }) {
  const { api } = useSecrets();
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async () => {
    if (!k) return;
    setBusy(true);
    setError(null);
    try {
      await api.deleteTransitKey(k.name, typed);
      onDone();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      open={!!k}
      onClose={onClose}
      onExited={() => (setTyped(""), setError(null))}
      busy={busy}
      title={k ? `Delete ${k.name}?` : ""}
      lead="Everything it encrypted can never be decrypted again, by anyone, and its signatures stop checking. To stop using older versions only, retire them instead."
      footer={
        <>
          <button className={ghost} onClick={onClose}>
            Cancel
          </button>
          <button className={dangerButton} disabled={busy || !k || typed !== k.name} onClick={run}>
            {busy ? "Deleting…" : "Delete for good"}
          </button>
        </>
      }
    >
      {k && (
        <label className="block">
          <span className="mb-1 block text-[11px] font-medium text-subtle">
            Type <span className="font-mono text-fg">{k.name}</span> to confirm
          </span>
          <input autoFocus value={typed} onChange={(e) => setTyped(e.target.value)} spellCheck={false} className={`${field} font-mono`} />
        </label>
      )}
      <ErrorNote error={error} className="mt-2" />
    </Dialog>
  );
}
