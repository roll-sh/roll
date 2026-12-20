import { Check, Copy, FileSignature, FileUp, ListChecks, Plus, RotateCw, Router, ShieldCheck, Smartphone, Trash2, Workflow } from "lucide-react";
import { copyOrSay, showNotice } from "@/lib/notice";
import { useState } from "react";
import type { AcmeBinding, AcmeChange, AcmeDevice, Ca, CaRevokeReason, DeviceAttest, EstBinding, NewAcmeDevice, NewAcmeKey, NewEstKey, SignedCertificate } from "@/lib/secrets-api";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, saveText, Section, sized, textareaField, useLoad } from "./ui";
import { copySecret, copyText } from "@/lib/clipboard";
import { Switch } from "../ui";
import { EstProxies } from "./est-proxies";
import { Scep } from "./scep";
import { confirmAction } from "@/components/confirm-dialog";

const DOMAIN = /^(?!-)[a-z0-9-]{1,63}(\.(?!-)[a-z0-9-]{1,63})*$/;

/**
 * Certificate authorities (docs/secrets.md, "Certificates"): a CA of the project's own that signs
 * short-lived TLS certificates for its domains, for mTLS between services. Its key never leaves
 * roll; link TLS_CERT, TLS_KEY and TLS_CA to it (Link a resource) with the names a certificate is for.
 */
export function Cas() {
  const { api } = useSecrets();
  const list = useLoad(() => api.cas(), [api]);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [domains, setDomains] = useState("");
  const [allowIp, setAllowIp] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const [signing, setSigning] = useState<string | null>(null);
  const [viewing, setViewing] = useState<string | null>(null);
  const [acme, setAcme] = useState<string | null>(null);
  const [est, setEst] = useState<string | null>(null);
  const [scep, setScep] = useState<string | null>(null);
  // A pending intermediate's signed certificate, or a root's renewal.
  const [tending, setTending] = useState<string | null>(null);
  const list_ = domains.split(",").map((d) => d.trim().toLowerCase()).filter(Boolean);
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name) && list_.length > 0 && list_.every((d) => DOMAIN.test(d));

  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.addCa({ name, domains: list_, allow_ip: allowIp });
      setAdding(false);
      setName("");
      setDomains("");
      setAllowIp(false);
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const del = (c: Ca) =>
    api.deleteCa(c.id).then(
      () => (setDeleting(null), list.reload()),
      (e) => (setDeleting(null), setError(errorText(e))),
    );
  const copy = (c: Ca) => {
    void copyText(c.certificate).catch(() => {});
    setCopied(c.id);
    setTimeout(() => setCopied(null), 1200);
  };

  return (
    <Section
      title="Certificate authorities"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add a CA
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">
        Short-lived TLS certificates for services, signed by a CA of this project&apos;s own whose key never leaves roll. Link <span className="font-mono">TLS_CERT</span>,{" "}
        <span className="font-mono">TLS_KEY</span> and <span className="font-mono">TLS_CA</span> to it with the names a certificate is for: dynamic gives each lease its own, managed rotates one.
        Clients trust the CA&apos;s certificate, which is limited to its domains.
      </p>
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      {adding && (
        <form
          className="rise mb-3 flex flex-wrap items-end gap-2 rounded-xl border border-line-2 bg-panel p-3"
          onSubmit={(e) => {
            e.preventDefault();
            if (ok && !busy) void add();
          }}
        >
          <label className="w-40">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Name</span>
            <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="internal" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="min-w-56 flex-1">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Domains it signs for (comma-separated)</span>
            <input value={domains} onChange={(e) => setDomains(e.target.value)} placeholder="svc.internal" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="flex h-8 items-center gap-1.5 text-[12px] text-muted">
            <input type="checkbox" checked={allowIp} onChange={(e) => setAllowIp(e.target.checked)} /> IP addresses too
          </label>
          <button type="submit" className={primary} disabled={!ok || busy}>
            {busy ? "Making it…" : "Make CA"}
          </button>
          <button type="button" className={ghost} onClick={() => setAdding(false)}>
            Cancel
          </button>
        </form>
      )}
      {list.data && list.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No certificate authorities. Make one to give services TLS certificates without running a CA.</p>
      ) : (
        list.data && (
          <div className={`${card} divide-y divide-line`}>
            {list.data.map((c) => (
              <div key={c.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <ShieldCheck className="size-3.5 text-muted" />
                <span className="font-mono text-[12px]">{c.name}</span>
                <span className="min-w-0 truncate font-mono text-[11.5px] text-subtle">{c.domains.join(", ")}{c.allow_ip ? " · IPs" : ""}</span>
                <span className="text-[11px] text-subtle">up to {c.max_days} days</span>
                {c.status === "pending" && <span className="text-[11px] text-muted">pending its signed certificate</span>}
                {c.unconstrained && (
                  <span className="rounded-md border border-line-2 px-1.5 text-[10.5px] text-danger" title="Its certificate has no name constraints within its domains (installed with unconstrained: true): only your root limits what it may sign">
                    no name constraints
                  </span>
                )}
                <span className="ml-auto text-[11px] text-subtle">
                  made {ago(c.created_at)} · <ActorMark who={c.created_by} />
                </span>
                {(c.status === "pending" || !c.intermediate) && (
                  <button
                    className={ghost}
                    onClick={() => (setSigning(null), setViewing(null), setAcme(null), setEst(null), setScep(null), setTending((t) => (t === c.id ? null : c.id)))}
                    aria-expanded={tending === c.id}
                    aria-label={c.status === "pending" ? `Install ${c.name}'s signed certificate` : `Renew ${c.name}`}
                    title={c.status === "pending" ? "Its CSR for your root to sign, and the certificate it signed" : "A new certificate for the root, with the same key or a new one"}
                  >
                    {c.status === "pending" ? <FileUp className="size-3.5" /> : <RotateCw className="size-3.5" />}
                  </button>
                )}
                <button className={ghost} onClick={() => (setSigning(null), setViewing(null), setTending(null), setEst(null), setScep(null), setAcme((a) => (a === c.id ? null : c.id)))} aria-expanded={acme === c.id} aria-label={`ACME on ${c.name}`} title="ACME: cert-manager, certbot, lego and Caddy get certificates with a binding's key">
                  <Workflow className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => (setSigning(null), setViewing(null), setTending(null), setAcme(null), setScep(null), setEst((a) => (a === c.id ? null : c.id)))} aria-expanded={est === c.id} aria-label={`EST on ${c.name}`} title="EST: routers, Wi-Fi clients, IoT devices and printers enrol with a binding's username and password">
                  <Router className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => (setSigning(null), setViewing(null), setTending(null), setAcme(null), setEst(null), setScep((a) => (a === c.id ? null : c.id)))} aria-expanded={scep === c.id} aria-label={`SCEP on ${c.name}`} title="SCEP: an MDM's fleet (Intune, Jamf, Apple's SCEP payload) enrols with a binding's challenge">
                  <Smartphone className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => (setSigning(null), setAcme(null), setEst(null), setScep(null), setTending(null), setViewing((v) => (v === c.id ? null : c.id)))} aria-expanded={viewing === c.id} aria-label={`Certificates ${c.name} signed`} title="What it signed that hasn't expired; revoke one">
                  <ListChecks className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => (setViewing(null), setAcme(null), setEst(null), setScep(null), setTending(null), setSigning((s) => (s === c.id ? null : c.id)))} aria-expanded={signing === c.id} aria-label={`Sign a CSR with ${c.name}`} title="Sign a CSR: the device or mesh keeps its private key">
                  <FileSignature className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => copy(c)} aria-label={`Copy ${c.name}'s certificate`} title="Copy the CA's certificate (PEM) for clients to trust">
                  {copied === c.id ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
                </button>
                {deleting === c.id ? (
                  <span className="flex gap-1">
                    <button className={dangerButton} onClick={() => del(c)}>
                      Delete
                    </button>
                    <button className={ghost} onClick={() => setDeleting(null)}>
                      Keep
                    </button>
                  </span>
                ) : (
                  <button className={ghost} onClick={() => setDeleting(c.id)} aria-label={`Delete the CA ${c.name}`}>
                    <Trash2 className="size-3.5" />
                  </button>
                )}
                {signing === c.id && <SignCsr ca={c} />}
                {viewing === c.id && <Certificates ca={c} />}
                {acme === c.id && <Acme ca={c} />}
                {est === c.id && <Est ca={c} />}
                {scep === c.id && <Scep ca={c} />}
                {tending === c.id && (c.status === "pending" ? <InstallChain ca={c} onDone={() => (setTending(null), list.reload())} /> : <RenewRoot ca={c} onDone={() => (setTending(null), list.reload())} />)}
              </div>
            ))}
          </div>
        )
      )}
    </Section>
  );
}

/** Paste a CSR, get its certificate: names within the CA's policy, its key stays where it was made. */
function SignCsr({ ca }: { ca: Ca }) {
  const { api } = useSecrets();
  const [csr, setCsr] = useState("");
  const [days, setDays] = useState(Math.min(30, ca.max_days));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [signed, setSigned] = useState<SignedCertificate | null>(null);
  const [copied, setCopied] = useState(false);
  const ok = csr.includes("BEGIN CERTIFICATE REQUEST") && days >= 1 && days <= ca.max_days;
  const sign = async () => {
    setBusy(true);
    setError(null);
    try {
      setSigned(await api.signCsr(ca.id, csr.trim(), days));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="rise basis-full space-y-2 pt-1">
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      {signed ? (
        <>
          <p className="text-[11.5px] text-muted">
            For <span className="font-mono text-fg">{signed.names.join(", ")}</span> until {new Date(signed.not_after).toISOString().slice(0, 10)} · serial <span className="font-mono">{signed.serial.slice(0, 16)}…</span>
          </p>
          <textarea readOnly value={signed.certificate} rows={6} className={`${textareaField} font-mono text-[11px]`} aria-label="The signed certificate" />
          <div className="flex gap-2">
            <button
              className={button}
              onClick={() => {
                void copyText(signed.certificate).catch(() => {});
                setCopied(true);
                setTimeout(() => setCopied(false), 1200);
              }}
            >
              {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />} Copy certificate
            </button>
            <button className={ghost} onClick={() => (setSigned(null), setCsr(""))}>
              Sign another
            </button>
          </div>
        </>
      ) : (
        <form
          className="space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (ok && !busy) void sign();
          }}
        >
          <textarea
            autoFocus
            value={csr}
            onChange={(e) => setCsr(e.target.value)}
            rows={5}
            spellCheck={false}
            placeholder={"-----BEGIN CERTIFICATE REQUEST-----\n…"}
            aria-label="The CSR (PEM)"
            className={`${textareaField} font-mono text-[11px]`}
          />
          <div className="flex flex-wrap items-center gap-2">
            <label className="flex items-center gap-1.5 whitespace-nowrap text-[12px] text-muted">
              Valid for
              <input type="number" min={1} max={ca.max_days} value={days} onChange={(e) => setDays(Number(e.target.value))} className={`${field} h-7 w-16 font-mono text-[12px]`} aria-label="Days" />
              days
            </label>
            <span className="text-[11px] text-subtle">Only its key and subjectAltName names are used; each must be under {ca.domains.join(", ")}.</span>
            <button type="submit" className={`${primary} ml-auto`} disabled={!ok || busy}>
              {busy ? "Signing…" : "Sign"}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}

/**
 * A pending intermediate made active (`PUT …/cas/{id}/chain`): its CSR, for the root you run to
 * sign, then the certificate it signed and the chain up to that root. roll checks it's for the
 * CA's key, a CA's, valid now, and name-constrained to its domains (unless it says otherwise).
 */
function InstallChain({ ca, onDone }: { ca: Ca; onDone: () => void }) {
  const { api } = useSecrets();
  const [certificate, setCertificate] = useState("");
  const [chain, setChain] = useState("");
  const [unconstrained, setUnconstrained] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const ok = certificate.includes("BEGIN CERTIFICATE");
  const install = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.installCaChain(ca.id, { certificate: certificate.trim(), chain: chain.trim() || undefined, unconstrained: unconstrained || undefined });
      showNotice({ text: `${ca.name} is active: it signs for ${ca.domains.join(", ")} now.` });
      onDone();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="rise basis-full space-y-2 pt-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok && !busy) void install();
      }}
    >
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      {ca.csr && (
        <div className="flex flex-wrap items-center gap-2 text-[11.5px] text-muted">
          <span>1. Sign its CSR with your root, as an intermediate CA name-constrained to {ca.domains.join(", ")}.</span>
          <button
            type="button"
            className={button}
            onClick={() =>
              void copyOrSay(ca.csr!).then((done) => {
                if (!done) return;
                setCopied(true);
                setTimeout(() => setCopied(false), 1200);
              })
            }
          >
            {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />} Copy the CSR
          </button>
        </div>
      )}
      <p className="text-[11.5px] text-muted">2. Paste the certificate your root signed, and the chain up to the root.</p>
      <textarea autoFocus value={certificate} onChange={(e) => setCertificate(e.target.value)} rows={5} spellCheck={false} placeholder={"-----BEGIN CERTIFICATE-----\n…"} aria-label="The signed certificate (PEM)" className={`${textareaField} font-mono text-[11px]`} />
      <textarea value={chain} onChange={(e) => setChain(e.target.value)} rows={3} spellCheck={false} placeholder="The chain to your root, PEM (optional when the root signed it directly)" aria-label="The chain (PEM)" className={`${textareaField} font-mono text-[11px]`} />
      <div className="flex flex-wrap items-center gap-2">
        <label className="flex items-center gap-1.5 text-[12px] text-muted" title="Accept a certificate with no name constraints within its domains: only your root then limits what it may sign">
          <input type="checkbox" checked={unconstrained} onChange={(e) => setUnconstrained(e.target.checked)} /> It has no name constraints, and that&apos;s meant
        </label>
        <button type="submit" className={`${primary} ml-auto`} disabled={!ok || busy}>
          {busy ? "Checking it…" : "Install"}
        </button>
        <button type="button" className={ghost} onClick={onDone}>
          Cancel
        </button>
      </div>
    </form>
  );
}

/**
 * A root's new certificate (`POST …/cas/{id}/renew`): the same subject for `days`. With a new key,
 * the old root and the new one are each signed by the other while the old lasts, so clients that
 * trust either keep working through the move.
 */
function RenewRoot({ ca, onDone }: { ca: Ca; onDone: () => void }) {
  const { api } = useSecrets();
  const [days, setDays] = useState(3650);
  const [rekey, setRekey] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ok = Number.isInteger(days) && days >= 1 && days <= 3650;
  const renew = async () => {
    setBusy(true);
    setError(null);
    try {
      const r = await api.renewCa(ca.id, { days, rekey: rekey || undefined });
      showNotice({ text: rekey ? `${ca.name} has a new key (generation ${r.generation}). Give clients its new certificate; the old one is cross-signed while it lasts.` : `${ca.name} has a new certificate for ${days} days, with the same key.` });
      onDone();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="rise basis-full space-y-2 pt-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok && !busy) void renew();
      }}
    >
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      <div className="flex flex-wrap items-center gap-3">
        <label className="flex items-center gap-1.5 whitespace-nowrap text-[12px] text-muted">
          Valid for
          <input type="number" min={1} max={3650} value={days} onChange={(e) => setDays(Number(e.target.value))} className={`${field} h-7 w-20 font-mono text-[12px]`} aria-label="Days" />
          days
        </label>
        <label className="flex items-center gap-1.5 text-[12px] text-muted">
          <input type="checkbox" checked={rekey} onChange={(e) => setRekey(e.target.checked)} /> With a new key
        </label>
        <button type="submit" className={`${primary} ml-auto`} disabled={!ok || busy}>
          {busy ? "Renewing…" : "Renew"}
        </button>
        <button type="button" className={ghost} onClick={onDone}>
          Cancel
        </button>
      </div>
      <p className="text-[11px] text-subtle">
        {rekey ? "A new key: clients need the new certificate. The old root and the new one are signed by each other while the old one lasts, so either trust keeps working." : "The same key: what it signed stays valid, and clients that trust it need its new certificate only once the old one ends."}
      </p>
    </form>
  );
}

/** RFC 5280's reasons, as the Revoke confirm offers them; none: the CRL and OCSP carry no reason. */
const REASONS: { value: CaRevokeReason; label: string }[] = [
  { value: "keyCompromise", label: "Key compromised" },
  { value: "affiliationChanged", label: "Affiliation changed" },
  { value: "superseded", label: "Superseded" },
  { value: "cessationOfOperation", label: "No longer used" },
  { value: "caCompromise", label: "CA compromised" },
];

const reasonField = sized.replace("h-8 ", "h-7 ").replace("text-[12.5px]", "text-[11.5px]");

/** What a CA signed that hasn't expired; revoking one puts it on the CA's CRL, with its reason. */
function Certificates({ ca }: { ca: Ca }) {
  const { api } = useSecrets();
  const list = useLoad(() => api.caCertificates(ca.id), [api, ca.id]);
  const [confirm, setConfirm] = useState<string | null>(null);
  const [reason, setReason] = useState<CaRevokeReason | "">("");
  const [error, setError] = useState<string | null>(null);
  const revoke = (serial: string) =>
    api.revokeCertificate(ca.id, serial, reason || undefined).then(
      () => (setConfirm(null), setReason(""), list.reload()),
      (e) => (setConfirm(null), setError(errorText(e))),
    );
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  return (
    <div className="rise basis-full space-y-2 pt-1">
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} />
      {list.data && list.data.length === 0 && <p className="text-[11.5px] text-muted">Nothing it signed is still valid.</p>}
      {list.data && list.data.length > 0 && (
        <div className="divide-y divide-line rounded-lg border border-line">
          {list.data.map((x) => (
            <div key={x.serial} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1.5 text-[11.5px]">
              <span className="font-mono text-fg">{x.names.join(", ")}</span>
              <span className="rounded border border-line-2 px-1 text-[10.5px] text-subtle">{x.source === "csr" ? "CSR" : x.source === "acme" ? "ACME" : x.source === "est" ? "EST" : x.source === "scep" ? "SCEP" : x.source === "scep-ra" ? "SCEP RA" : "link"}</span>
              <span className="font-mono text-[10.5px] text-subtle" title={x.serial}>
                {x.serial.slice(0, 12)}…
              </span>
              {x.revoked_at ? (
                <span className="ml-auto text-danger">
                  revoked {day(x.revoked_at)}
                  {x.reason && <span className="text-subtle"> · {REASONS.find((r) => r.value === x.reason)?.label.toLowerCase() ?? x.reason}</span>}
                </span>
              ) : (
                <>
                  <span className="ml-auto text-subtle">until {day(x.not_after)}</span>
                  {confirm === x.serial ? (
                    <span className="flex gap-1">
                      <select value={reason} onChange={(e) => setReason(e.target.value as CaRevokeReason | "")} aria-label="Why it's revoked" title="On the CA's revocation list and OCSP answers" className={reasonField}>
                        <option value="">No reason given</option>
                        {REASONS.map((r) => (
                          <option key={r.value} value={r.value}>
                            {r.label}
                          </option>
                        ))}
                      </select>
                      <button className={dangerButton} onClick={() => void revoke(x.serial)}>
                        Revoke
                      </button>
                      <button className={ghost} onClick={() => (setConfirm(null), setReason(""))}>
                        Keep
                      </button>
                    </span>
                  ) : (
                    <button className={`${ghost} h-6`} onClick={() => setConfirm(x.serial)} title="Put it on the CA's revocation list until it expires">
                      Revoke
                    </button>
                  )}
                </>
              )}
            </div>
          ))}
        </div>
      )}
      <p className="text-[11px] text-subtle">
        Clients that check revocation fetch the CA&apos;s list at <span className="font-mono">/v1/secrets/crl/{ca.id}</span>, which every certificate names.
      </p>
    </div>
  );
}

/** A cert-manager ClusterIssuer for a CA's ACME directory; its HMAC key goes in the Secret `roll-<ca>-eab`. */
function clusterIssuer(ca: string, directory: string, keyId: string) {
  return `apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata:
  name: roll-${ca}
spec:
  acme:
    server: ${directory}
    privateKeySecretRef:
      name: roll-${ca}-acme-account
    externalAccountBinding:
      keyID: ${keyId}
      keySecretRef:
        name: roll-${ca}-eab
        key: secret
    solvers:
      - http01:
          ingress:
            ingressClassName: nginx`;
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
        setTimeout(() => setCopied(false), 1200);
      }}
    >
      {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
    </button>
  );
}

/**
 * ACME on a CA (docs/secrets.md, "ACME"): its directory URL, External Account Bindings (each
 * key shown once, revoked here), pre-authorized names, the device attestations it takes and its
 * device inventory.
 */
function Acme({ ca }: { ca: Ca }) {
  const { api } = useSecrets();
  const settings = useLoad(() => api.caAcme(ca.id), [api, ca.id]);
  const [error, setError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [made, setMade] = useState<NewAcmeKey | null>(null);
  const [confirm, setConfirm] = useState<string | null>(null);
  const s = settings.data;
  const change = (c: AcmeChange) =>
    api.setCaAcme(ca.id, c).then(
      () => settings.reload(),
      (e) => setError(errorText(e)),
    );
  const togglePre = (on: boolean) => change({ pre_authorize: on });
  const setDevices = (d: Partial<DeviceAttest>) => {
    if (!s) return;
    const next = { ...s.device_attest, ...d };
    // StrongBox is Android's, and accounts without a binding need a vendor: they go off with them.
    const on = next.apple || next.android;
    void change({ device_attest: { ...next, require_strongbox: next.android && next.require_strongbox, no_binding: on && next.no_binding } });
  };
  const revoke = (b: AcmeBinding) =>
    api.revokeAcmeBinding(ca.id, b.id).then(
      () => (setConfirm(null), settings.reload()),
      (e) => (setConfirm(null), setError(errorText(e))),
    );
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  return (
    <div className="rise basis-full space-y-2 pt-1">
      <ErrorNote error={error ?? settings.error} onDismiss={error ? () => setError(null) : undefined} />
      {s && (
        <>
          <div className="flex items-center gap-2 text-[11.5px]">
            <span className="text-subtle">Directory</span>
            <span className="min-w-0 truncate font-mono text-fg">{s.directory}</span>
            <CopyButton text={s.directory} label="Copy the directory URL" />
          </div>
          <label className="flex items-start gap-2 text-[11.5px] text-muted">
            <input type="checkbox" className="mt-0.5" checked={s.pre_authorize} onChange={(e) => void togglePre(e.target.checked)} />
            <span>
              Pre-authorize names: a binding&apos;s names are valid without a challenge, for clusters whose names roll can&apos;t reach (cert-manager inside a VPC). The binding&apos;s HMAC key is
              then the whole proof.
              {!s.pre_authorize && s.challenges.length > 0 && <span className="text-subtle"> Otherwise each name is proven with {s.challenges.join(" or ")}.</span>}
              {!s.pre_authorize && s.challenges.length === 0 && <span className="text-danger"> This server validates no challenges, so nothing can be ordered until it&apos;s on.</span>}
            </span>
          </label>
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px] text-muted">
            <span className="text-subtle" title="device-attest-01: a device's serial number, proven by a hardware attestation of the key it gets a certificate for">
              Devices
            </span>
            <label className="flex items-center gap-1.5">
              <input type="checkbox" checked={s.device_attest.apple} onChange={(e) => setDevices({ apple: e.target.checked })} />
              Apple
            </label>
            <label className="flex items-center gap-1.5">
              <input type="checkbox" checked={s.device_attest.android} onChange={(e) => setDevices({ android: e.target.checked })} />
              Android
            </label>
            {s.device_attest.android && (
              <label className="flex items-center gap-1.5">
                <input type="checkbox" checked={s.device_attest.require_strongbox} onChange={(e) => setDevices({ require_strongbox: e.target.checked })} />
                StrongBox only
              </label>
            )}
            {(s.device_attest.apple || s.device_attest.android) && (
              <label className="flex items-center gap-1.5" title="Apple's MDM ACME payload sends no binding: such an account orders only a device on the inventory below, with a hardware attestation">
                <input type="checkbox" checked={s.device_attest.no_binding} onChange={(e) => setDevices({ no_binding: e.target.checked })} />
                Without a binding
              </label>
            )}
            <span className="text-subtle">
              {!(s.device_attest.apple || s.device_attest.android)
                ? "Off: no device is certified."
                : s.device_attest.no_binding
                  ? "Devices on the inventory enroll with no binding (Apple's MDM payload); others order with a binding that names nothing. Each proves itself with a hardware attestation."
                  : "Devices order their serial number with a binding that names nothing, and prove it with a hardware attestation."}
            </span>
          </div>
          {(s.device_attest.apple || s.device_attest.android) && <Devices ca={ca} total={s.devices} onChange={settings.reload} />}
          {made ? (
            <NewKey made={made} ca={ca} onDone={() => setMade(null)} />
          ) : adding ? (
            <NewBinding ca={ca} onMade={(k) => (setAdding(false), setMade(k as NewAcmeKey), settings.reload())} onCancel={() => setAdding(false)} />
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
                  <span className="text-subtle">
                    {b.accounts} account{b.accounts === 1 ? "" : "s"}
                  </span>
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
                        <button className={`${ghost} h-6`} onClick={() => setConfirm(b.id)} title="Its accounts stop at once">
                          Revoke
                        </button>
                      )}
                    </>
                  )}
                </div>
              ))}
            </div>
          )}
        </>
      )}
    </div>
  );
}

/**
 * Pasted devices: one a line, `identifier[,label[,YYYY-MM-DD end]]`; blank lines, `#` comments and
 * a CSV header are skipped.
 */
export function parseDevices(text: string): NewAcmeDevice[] | string {
  const out: NewAcmeDevice[] = [];
  for (const [i, raw] of text.split(/\r?\n/).entries()) {
    const line = raw.trim();
    if (!line || line.startsWith("#") || (i === 0 && /^identifier\b/i.test(line))) continue;
    const [identifier, label, end] = line.split(",").map((f) => f.trim());
    const d: NewAcmeDevice = { identifier };
    if (label) d.label = label;
    if (end) {
      const t = Date.parse(`${end}${end.length === 10 ? "T00:00:00Z" : ""}`);
      if (Number.isNaN(t)) return `line ${i + 1}: ${end} isn't a date (YYYY-MM-DD)`;
      d.expires_at = t;
    }
    out.push(d);
  }
  return out;
}

/**
 * A CA's device inventory: the serial numbers, UDIDs and IMEIs an account without a binding may
 * order. Pasted in (one a line or CSV), searched by prefix, a page at a time; taking one off
 * revokes the certificates it got through the inventory.
 */
function Devices({ ca, total, onChange }: { ca: Ca; total: number; onChange: () => void }) {
  const { api } = useSecrets();
  const [prefix, setPrefix] = useState("");
  const [after, setAfter] = useState<string[]>([]);
  const page = useLoad(() => api.acmeDevices(ca.id, { prefix, after: after.at(-1), limit: 50 }), [api, ca.id, prefix, after]);
  const [pasting, setPasting] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reload = () => (page.reload(), onChange());
  const add = () => {
    const parsed = parseDevices(text);
    if (typeof parsed === "string") return setError(parsed);
    if (parsed.length === 0) return setError("Paste one identifier a line");
    setBusy(true);
    api.addAcmeDevices(ca.id, parsed).then(
      (r) => (setBusy(false), setPasting(false), setText(""), showNotice({ text: `${r.added} added, ${r.updated} updated: ${r.total} on the inventory${r.revoked ? `; ${r.revoked} certificate${r.revoked === 1 ? "" : "s"} revoked` : ""}` }), reload()),
      (e) => (setBusy(false), setError(errorText(e))),
    );
  };
  const remove = (d: AcmeDevice) =>
    api.removeAcmeDevices(ca.id, [d.identifier]).then(
      (r) => (showNotice({ text: r.revoked ? `${d.identifier} removed; ${r.revoked} certificate${r.revoked === 1 ? "" : "s"} revoked` : `${d.identifier} removed` }), reload()),
      (e) => setError(errorText(e)),
    );
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  return (
    <div className="space-y-1.5 text-[11.5px]">
      <ErrorNote error={error ?? page.error} onDismiss={error ? () => setError(null) : undefined} />
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-subtle">
          Inventory · {total} device{total === 1 ? "" : "s"}
        </span>
        <input value={prefix} onChange={(e) => (setPrefix(e.target.value), setAfter([]))} placeholder="Find by identifier" aria-label="Find a device by its identifier's start" className={`${field} h-7 w-44 font-mono text-[11px]`} />
        {!pasting && (
          <button className={button} onClick={() => setPasting(true)}>
            <Plus className="size-3.5" /> Add devices
          </button>
        )}
      </div>
      {pasting && (
        <div className="space-y-1.5">
          <textarea autoFocus value={text} onChange={(e) => setText(e.target.value)} rows={4} spellCheck={false} placeholder={"C02TEST0001,Front desk iPad,2027-06-30\n00008030-0012345678901234"} aria-label="Devices, one a line: identifier, then optionally a label and an end date" className={`${textareaField} font-mono text-[11px]`} />
          <div className="flex items-center gap-2">
            <button className={primary} disabled={busy} onClick={add}>
              {busy ? "Adding…" : "Add"}
            </button>
            <button className={ghost} onClick={() => (setPasting(false), setText(""))}>
              Cancel
            </button>
            <span className="text-subtle">One a line: serial, UDID or IMEI, then optionally a label and an end (YYYY-MM-DD).</span>
          </div>
        </div>
      )}
      {page.data && page.data.devices.length > 0 && (
        <div className="divide-y divide-line rounded-lg border border-line">
          {page.data.devices.map((d) => (
            <div key={d.identifier} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1 text-[11.5px]">
              <span className="font-mono text-fg">{d.identifier}</span>
              {d.label && <span className="text-muted">{d.label}</span>}
              <span className="ml-auto text-subtle">{d.expires_at ? `until ${day(d.expires_at)}` : `added ${ago(d.added_at)}`}</span>
              <button className={`${ghost} h-6`} onClick={() => void remove(d)} title="Its orders stop at once; its certificates from the inventory are revoked">
                Remove
              </button>
            </div>
          ))}
        </div>
      )}
      {(after.length > 0 || page.data?.next) && (
        <div className="flex gap-2">
          <button className={ghost} disabled={after.length === 0} onClick={() => setAfter((a) => a.slice(0, -1))}>
            Previous
          </button>
          <button className={ghost} disabled={!page.data?.next} onClick={() => page.data?.next && setAfter((a) => [...a, page.data!.next!])}>
            Next
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * EST on a CA (docs/secrets.md, "EST"): its base URLs and enrolment bindings, each a username and
 * password shown once, revoked here. A binding is a one-time code by default; a batch's codes go
 * straight into a file the browser saves, never into the page.
 */
function Est({ ca }: { ca: Ca }) {
  const { api } = useSecrets();
  const settings = useLoad(() => api.caEst(ca.id), [api, ca.id]);
  const [error, setError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [made, setMade] = useState<NewEstKey | { saved: number; file: string } | null>(null);
  const [confirm, setConfirm] = useState<string | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const s = settings.data;
  const revoke = (b: EstBinding) =>
    api.revokeEstBinding(ca.id, b.id).then(
      () => (setConfirm(null), settings.reload()),
      (e) => (setConfirm(null), setError(errorText(e))),
    );
  const sameKey = (b: EstBinding, on: boolean) => api.editEstBinding(ca.id, b.id, { renew_same_key: on }).then(settings.reload, (e) => setError(errorText(e)));
  // Turning proxy-only off lets a request straight to roll in with the password alone: asked first.
  const proxyOnly = async (b: EstBinding, on: boolean) => {
    if (!on && !(await confirmAction(`${b.id} will take enrolments and reenrolls straight to roll again, with its password as the proof. Whatever ends TLS between your proxy and roll could then strip the proxy's headers and pass a request on as a direct one.`, { action: "Allow direct requests", danger: true }))) return;
    await api.editEstBinding(ca.id, b.id, { proxied_only: on }).then(settings.reload, (e) => setError(errorText(e)));
  };
  const day = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  const groups = s ? estGroups(s.bindings) : [];
  const row = (b: EstBinding) => (
    <div key={b.id} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1.5 text-[11.5px]">
      <span className="font-mono text-fg">{b.id}</span>
      {b.label && <span className="text-muted">{b.label}</span>}
      <span className="min-w-0 truncate font-mono text-[11px] text-subtle">{b.names ? b.names.join(", ") : "the CA's names"}</span>
      <span className="font-mono text-subtle">
        {b.uses}
        {b.max_uses !== null && `/${b.max_uses}`} enrolled
      </span>
      {b.client_cert && (
        <span className="text-subtle" title={`Enrolling ${b.client_cert === "required" ? "needs" : "checks"} a device certificate from ${(b.client_issuers ?? []).join(" or ")}, passed on by a TLS proxy below`}>
          device certificate {b.client_cert}
        </span>
      )}
      {b.revoked_at ? (
        <span className="ml-auto text-danger">revoked {day(b.revoked_at)}</span>
      ) : (
        <>
          <span className="flex items-center gap-1.5 text-subtle" title={b.renew_same_key ? "A reenroll's CSR must carry the key of the certificate it renews: its signature proves the device holds it" : "A reenroll may move onto a new key: the password is the only proof it comes from the device"}>
            <Switch checked={b.renew_same_key} onChange={(on) => void sameKey(b, on)} aria-label={`${b.id} renews onto the same key only`} />
            same key on renewal
          </span>
          <span className="flex items-center gap-1.5 text-subtle" title={b.proxied_only ? "Takes enrolments and reenrolls only through a TLS proxy the CA trusts, with its proof" : "A request straight to roll works with the password; a binding turns proxy-only by itself at its first request through a proxy"}>
            <Switch checked={b.proxied_only} onChange={(on) => void proxyOnly(b, on)} aria-label={`${b.id} takes requests only through a TLS proxy`} />
            proxy only
          </span>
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
            <button className={`${ghost} h-6`} onClick={() => setConfirm(b.id)} title="Its next request is refused">
              Revoke
            </button>
          )}
        </>
      )}
    </div>
  );
  return (
    <div className="rise basis-full space-y-2 pt-1">
      <ErrorNote error={error ?? settings.error} onDismiss={error ? () => setError(null) : undefined} />
      {s && (
        <>
          {[
            ["EST base", s.base],
            ["RFC 7030", s.well_known],
          ].map(([what, url]) => (
            <div key={what} className="flex items-center gap-2 text-[11.5px]">
              <span className="w-16 shrink-0 text-subtle">{what}</span>
              <span className="min-w-0 truncate font-mono text-fg">{url}</span>
              <CopyButton text={url} label={`Copy the ${what} URL`} />
            </div>
          ))}
          {made && "saved" in made ? (
            <div className="space-y-2 rounded-lg border border-line-2 p-2.5 text-[11.5px]">
              <p className="text-muted">
                Saved {made.saved} one-time code{made.saved === 1 ? "" : "s"} to <span className="font-mono text-fg">{made.file}</span>. They aren&apos;t shown again: keep the file somewhere only you can read, and delete it once the devices have enrolled.
              </p>
              <button className={ghost} onClick={() => setMade(null)}>
                Done
              </button>
            </div>
          ) : made ? (
            <div className="space-y-2 rounded-lg border border-line-2 p-2.5 text-[11.5px]">
              <p className="text-muted">Copy the password now: it isn&apos;t shown again. Devices send both with HTTP Basic.</p>
              {[
                ["Username", made.username],
                ["Password", made.password],
              ].map(([what, value]) => (
                <div key={what} className="flex items-center gap-2">
                  <span className="w-16 text-subtle">{what}</span>
                  <span className="min-w-0 truncate font-mono text-fg">{value}</span>
                  <CopyButton text={value} label={`Copy the ${what.toLowerCase()}`} />
                </div>
              ))}
              <p className="text-subtle">
                curl: <span className="font-mono">--user {made.username}:&lt;password&gt; -H &apos;Content-Type: application/pkcs10&apos; --data-binary @req.b64 {made.base}/simpleenroll</span>
              </p>
              <button className={ghost} onClick={() => setMade(null)}>
                Done
              </button>
            </div>
          ) : adding ? (
            <NewBinding
              ca={ca}
              est
              onMade={(k) => (setAdding(false), setMade(k as NewEstKey), settings.reload())}
              onSaved={(saved, file) => (setAdding(false), setMade({ saved, file }), settings.reload())}
              onCancel={() => setAdding(false)}
            />
          ) : (
            <button className={button} onClick={() => setAdding(true)}>
              <Plus className="size-3.5" /> New binding
            </button>
          )}
          {groups.length > 0 && (
            <div className="divide-y divide-line rounded-lg border border-line">
              {groups.map((g) =>
                g.batch === null ? (
                  row(g.bindings[0])
                ) : (
                  <div key={g.batch}>
                    <button className="flex w-full flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1.5 text-left text-[11.5px] hover:bg-fg/[0.03]" onClick={() => setOpen((o) => (o === g.batch ? null : g.batch))} aria-expanded={open === g.batch}>
                      <span className="font-mono text-fg">{g.bindings.length} one-time codes</span>
                      {g.bindings[0].label && <span className="text-muted">{g.bindings[0].label}</span>}
                      <span className="min-w-0 truncate font-mono text-[11px] text-subtle">{g.bindings[0].names ? g.bindings[0].names.join(", ") : "the CA's names"}</span>
                      <span className="font-mono text-subtle">
                        {g.bindings.filter((b) => b.uses > 0).length}/{g.bindings.length} enrolled
                      </span>
                      {g.bindings.some((b) => b.revoked_at) && <span className="text-subtle">{g.bindings.filter((b) => b.revoked_at).length} revoked</span>}
                      <span className="ml-auto text-subtle">{g.bindings[0].expires_at ? `until ${day(g.bindings[0].expires_at)}` : `made ${ago(g.bindings[0].created_at)}`}</span>
                    </button>
                    {open === g.batch && <div className="divide-y divide-line border-t border-line pl-3">{g.bindings.map(row)}</div>}
                  </div>
                ),
              )}
            </div>
          )}
          {s.total > s.bindings.length && <p className="text-[11px] text-subtle">The newest {s.bindings.length} of {s.total} bindings.</p>}
          <EstProxies ca={ca} proxies={s.proxies} onChange={settings.reload} />
        </>
      )}
    </div>
  );
}

/** A CA's EST bindings in their order, a batch's together as one group. */
function estGroups(bindings: EstBinding[]): { batch: string | null; bindings: EstBinding[] }[] {
  const out: { batch: string | null; bindings: EstBinding[] }[] = [];
  const byBatch = new Map<string, EstBinding[]>();
  for (const b of bindings) {
    if (b.batch === null) {
      out.push({ batch: null, bindings: [b] });
      continue;
    }
    const known = byBatch.get(b.batch);
    if (known) {
      known.push(b);
    } else {
      const group = [b];
      byBatch.set(b.batch, group);
      out.push({ batch: b.batch, bindings: group });
    }
  }
  return out;
}

/** A batch's codes as the CSV `roll secrets cas est add --out` writes. */
function estCsv(keys: NewEstKey[]): string {
  return ["username,password,base", ...keys.map((k) => `${k.username},${k.password},${k.base}`)].join("\n") + "\n";
}

/**
 * A new ACME or EST binding: a label, the names it's for (empty: the CA's), how long it lasts and
 * (EST) how many enrolments it makes (one by default) or how many one-time codes to make at once,
 * which the browser saves as a file (`onSaved`) rather than showing.
 */
function NewBinding({ ca, est, onMade, onSaved, onCancel }: { ca: Ca; est?: boolean; onMade: (k: NewAcmeKey | NewEstKey) => void; onSaved?: (count: number, file: string) => void; onCancel: () => void }) {
  const { api } = useSecrets();
  const [label, setLabel] = useState("");
  const [names, setNames] = useState("");
  const [days, setDays] = useState("");
  const [uses, setUses] = useState("");
  const [count, setCount] = useState("");
  const [sameKey, setSameKey] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const list = names.split(",").map((n) => n.trim().toLowerCase()).filter(Boolean);
  const ok = list.every((n) => DOMAIN.test(n) || /^[0-9a-f.:]+$/.test(n)) && (days === "" || (Number(days) >= 1 && Number(days) <= 3650)) && (uses === "" || (Number(uses) >= 1 && Number(uses) <= 100000)) && (count === "" || (Number(count) >= 1 && Number(count) <= 1000 && uses === ""));
  const make = async () => {
    setBusy(true);
    setError(null);
    try {
      const b = { label: label.trim() || undefined, names: list.length ? list : undefined, days: days ? Number(days) : undefined };
      if (est && count) {
        // Straight into a file: the codes are never kept in the page.
        const keys = await api.addEstBindings(ca.id, { ...b, count: Number(count), renew_same_key: sameKey });
        const file = `est-${ca.name}-${keys[0]?.batch ?? "codes"}.csv`;
        saveText(file, estCsv(keys), "text/csv");
        onSaved?.(keys.length, file);
      } else {
        onMade(await (est ? api.addEstBinding(ca.id, { ...b, max_uses: uses ? Number(uses) : undefined, renew_same_key: sameKey }) : api.addAcmeBinding(ca.id, b)));
      }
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
        <input autoFocus value={label} onChange={(e) => setLabel(e.target.value)} placeholder={est ? "floor-3" : "cluster-a"} className={`${field} text-[12px]`} />
      </label>
      <label className="min-w-48 flex-1">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Names (comma-separated; empty: {ca.domains.join(", ")})</span>
        <input value={names} onChange={(e) => setNames(e.target.value)} placeholder={`api.${ca.domains[0] ?? "svc.internal"}`} spellCheck={false} className={`${field} font-mono text-[12px]`} />
      </label>
      <label className="w-24">
        <span className="mb-1 block text-[11px] font-medium text-subtle">Days</span>
        <input value={days} onChange={(e) => setDays(e.target.value.replace(/\D/g, ""))} placeholder="no end" inputMode="numeric" className={`${field} font-mono text-[12px]`} />
      </label>
      {est && (
        <label className="w-24">
          <span className="mb-1 block text-[11px] font-medium text-subtle">Enrolments</span>
          <input value={uses} onChange={(e) => setUses(e.target.value.replace(/\D/g, ""))} placeholder="1" inputMode="numeric" disabled={count !== ""} title="A binding is a one-time code unless you allow more" className={`${field} font-mono text-[12px]`} />
        </label>
      )}
      {est && (
        <label className="w-24">
          <span className="mb-1 block text-[11px] font-medium text-subtle">Codes</span>
          <input value={count} onChange={(e) => setCount(e.target.value.replace(/\D/g, ""))} placeholder="1" inputMode="numeric" disabled={uses !== ""} title="Make up to 1,000 one-time codes for a fleet: they download as a CSV, not shown here" className={`${field} font-mono text-[12px]`} />
        </label>
      )}
      {est && (
        <span className="flex h-8 items-center gap-1.5 text-[11.5px] text-subtle" title="A reenroll's CSR must carry the key of the certificate it renews: its signature proves the device holds it">
          <Switch checked={sameKey} onChange={setSameKey} aria-label="Renew onto the same key only" />
          same key on renewal
        </span>
      )}
      <button type="submit" className={primary} disabled={!ok || busy}>
        {busy ? "Making it…" : est && count ? `Make ${count} code${count === "1" ? "" : "s"}` : "Make binding"}
      </button>
      <button type="button" className={ghost} onClick={onCancel}>
        Cancel
      </button>
    </form>
  );
}

/** A binding's key, shown this once, with what cert-manager, certbot and lego take. */
function NewKey({ made, ca, onDone }: { made: NewAcmeKey; ca: Ca; onDone: () => void }) {
  const issuer = clusterIssuer(ca.name, made.directory, made.key_id);
  return (
    <div className="space-y-2 rounded-lg border border-line-2 p-2.5 text-[11.5px]">
      <p className="text-muted">Copy the HMAC key now: it isn&apos;t shown again.</p>
      <div className="flex items-center gap-2">
        <span className="w-16 text-subtle">Key id</span>
        <span title={made.key_id} className="min-w-0 truncate font-mono text-fg">{made.key_id}</span>
        <CopyButton text={made.key_id} label="Copy the key id" />
      </div>
      <div className="flex items-center gap-2">
        <span className="w-16 text-subtle">HMAC key</span>
        <span title={made.hmac_key} className="min-w-0 truncate font-mono text-fg">{made.hmac_key}</span>
        <CopyButton text={made.hmac_key} label="Copy the HMAC key" />
      </div>
      <p className="text-subtle">
        cert-manager: <span className="font-mono">kubectl -n cert-manager create secret generic roll-{ca.name}-eab --from-literal secret=&lt;HMAC key&gt;</span>, then:
      </p>
      <textarea readOnly value={issuer} rows={8} className={`${textareaField} font-mono text-[11px]`} aria-label="cert-manager ClusterIssuer" />
      <p className="text-subtle">
        certbot: <span className="font-mono">--server {made.directory} --eab-kid {made.key_id} --eab-hmac-key &lt;HMAC key&gt;</span>
      </p>
      <button className={ghost} onClick={onDone}>
        Done
      </button>
    </div>
  );
}
