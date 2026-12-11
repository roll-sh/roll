import { Check, Copy, FileSignature, Plus, Server, Terminal, Trash2 } from "lucide-react";
import { useState } from "react";
import type { HostCertificate, SshCa, UserCertificate } from "@/lib/secrets-api";
import { copyOrSay } from "@/lib/notice";
import { publicKeyProblem } from "@/lib/secrets-ssh";
import { Segmented } from "../agents/ui/toggle-group";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, Section, textareaField, useLoad } from "./ui";
import { copyText } from "@/lib/clipboard";

const LOGIN = /^[A-Za-z0-9._][A-Za-z0-9._-]{0,63}$/;
const DOMAIN = /^(?!-)[a-z0-9-]{1,63}(\.(?!-)[a-z0-9-]{1,63})*$/;

/**
 * SSH CAs (docs/secrets.md, "SSH certificates"): a project's own SSH CA that signs short-lived user
 * certificates for the logins its policy allows. Servers trust its public key (TrustedUserCAKeys)
 * instead of everyone's keys; link SSH_CERT and SSH_KEY to it with the logins a certificate is for.
 */
export function SshCas() {
  const { api } = useSecrets();
  const list = useLoad(() => api.sshCas(), [api]);
  const [adding, setAdding] = useState(false);
  const [signing, setSigning] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [logins, setLogins] = useState("");
  const [hours, setHours] = useState("8");
  const [hostDomains, setHostDomains] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const principals = logins.split(",").map((l) => l.trim()).filter(Boolean);
  const domains = hostDomains.split(",").map((d) => d.trim().toLowerCase()).filter(Boolean);
  const h = Number(hours);
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name) && principals.length + domains.length > 0 && principals.every((p) => LOGIN.test(p)) && domains.every((d) => DOMAIN.test(d)) && Number.isInteger(h) && h >= 1 && h <= 168;

  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.addSshCa({ name, principals, max_hours: h, host_domains: domains });
      setAdding(false);
      setName("");
      setLogins("");
      setHostDomains("");
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const del = (c: SshCa) =>
    api.deleteSshCa(c.id).then(
      () => (setDeleting(null), list.reload()),
      (e) => (setDeleting(null), setError(errorText(e))),
    );
  const copy = (c: SshCa, what: "key" | "hosts") => {
    void copyText(what === "key" ? c.public_key : (c.known_hosts ?? "")).catch(() => {});
    setCopied(`${c.id}:${what}`);
    setTimeout(() => setCopied(null), 1200);
  };

  return (
    <Section
      title="SSH certificate authorities"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add an SSH CA
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">
        Short-lived SSH user certificates instead of long-lived keys on every server: servers trust the CA&apos;s public key (<span className="font-mono">TrustedUserCAKeys</span>), and each lease of{" "}
        <span className="font-mono">SSH_CERT</span> and <span className="font-mono">SSH_KEY</span> gets a key and certificate for the logins you link, ending with it. With host domains, it also signs
        servers&apos; host keys (<span className="font-mono">roll secrets ssh-cas sign-host</span>), and clients trust them through its <span className="font-mono">known_hosts</span> line instead of on first use.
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
            <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="ops" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="min-w-56 flex-1">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Logins it signs for (comma-separated)</span>
            <input value={logins} onChange={(e) => setLogins(e.target.value)} placeholder="deploy, ubuntu" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="min-w-48 flex-1">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Host domains it signs servers for (optional)</span>
            <input value={hostDomains} onChange={(e) => setHostDomains(e.target.value)} placeholder="svc.internal" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="w-28">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Longest (hours)</span>
            <input value={hours} onChange={(e) => setHours(e.target.value)} inputMode="numeric" className={`${field} font-mono text-[12px]`} />
          </label>
          <button type="submit" className={primary} disabled={!ok || busy}>
            {busy ? "Making it…" : "Make SSH CA"}
          </button>
          <button type="button" className={ghost} onClick={() => setAdding(false)}>
            Cancel
          </button>
        </form>
      )}
      {list.data && list.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No SSH CAs. Make one to give jobs and people short-lived SSH certificates.</p>
      ) : (
        list.data && (
          <div className={`${card} divide-y divide-line`}>
            {list.data.map((c) => (
              <div key={c.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <Terminal className="size-3.5 text-muted" />
                <span className="font-mono text-[12px]">{c.name}</span>
                <span className="min-w-0 truncate font-mono text-[11.5px] text-subtle">
                  {[...c.principals, ...(c.host_domains ?? []).map((d) => `hosts under ${d}`)].join(", ")}
                </span>
                <span className="text-[11px] text-subtle">up to {c.max_hours} h</span>
                <span className="ml-auto text-[11px] text-subtle">
                  made {ago(c.created_at)} · <ActorMark who={c.created_by} />
                </span>
                {c.known_hosts && (
                  <button className={ghost} onClick={() => copy(c, "hosts")} aria-label={`Copy ${c.name}'s known_hosts line`} title="Copy the known_hosts line (@cert-authority) that trusts the servers it signs; sign a server's key with roll secrets ssh-cas sign-host">
                    {copied === `${c.id}:hosts` ? <Check className="size-3.5 text-ok" /> : <Server className="size-3.5" />}
                  </button>
                )}
                <button className={ghost} onClick={() => setSigning((s) => (s === c.id ? null : c.id))} aria-expanded={signing === c.id} aria-label={`Sign a key with ${c.name}`} title="Certify a key you already have: a person's for a login, or a server's for its names">
                  <FileSignature className="size-3.5" />
                </button>
                <button className={ghost} onClick={() => copy(c, "key")} aria-label={`Copy ${c.name}'s public key`} title="Copy the CA's public key, for servers' TrustedUserCAKeys">
                  {copied === `${c.id}:key` ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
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
                  <button className={ghost} onClick={() => setDeleting(c.id)} aria-label={`Delete the SSH CA ${c.name}`}>
                    <Trash2 className="size-3.5" />
                  </button>
                )}
                {signing === c.id && <SignKey ca={c} />}
              </div>
            ))}
          </div>
        )
      )}
    </Section>
  );
}

/**
 * A key you already have certified (docs/secrets.md, "SSH certificates"): a person's for logins the
 * CA allows (`sign-user`), or a server's host key for names under its host domains (`sign-host`).
 * Only the public key line goes to roll; a private key pasted by mistake is refused here.
 */
function SignKey({ ca }: { ca: SshCa }) {
  const { api } = useSecrets();
  const users = ca.principals.length > 0;
  const hostsToo = (ca.host_domains?.length ?? 0) > 0;
  const [kind, setKind] = useState<"user" | "host">(users ? "user" : "host");
  const [key, setKey] = useState("");
  const [logins, setLogins] = useState<string[]>(ca.principals.length === 1 ? ca.principals : []);
  const [minutes, setMinutes] = useState(60);
  const [hosts, setHosts] = useState("");
  const [days, setDays] = useState(Math.min(90, ca.max_host_days));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<UserCertificate | HostCertificate | null>(null);
  const problem = key.trim() ? publicKeyProblem(key) : null;
  const hostList = hosts.split(/[\s,]+/).filter(Boolean);
  const ok = !!key.trim() && !problem && (kind === "user" ? logins.length > 0 && minutes >= 1 && minutes <= ca.max_hours * 60 : hostList.length > 0 && days >= 1 && days <= ca.max_host_days);
  const sign = async () => {
    setBusy(true);
    setError(null);
    try {
      setMade(kind === "user" ? await api.signUserKey(ca.id, { public_key: key.trim(), principals: logins, ttl_minutes: minutes }) : await api.signHostKey(ca.id, { public_key: key.trim(), hosts: hostList, days }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  if (made)
    return (
      <div className="rise basis-full space-y-2 pt-1">
        <p className="text-[11.5px] text-muted">
          {"principals" in made ? `For ${made.principals.join(", ")}` : `For ${made.hosts.join(", ")}`} until {new Date(made.valid_before).toISOString().slice(0, 16).replace("T", " ")} UTC · serial{" "}
          <span className="font-mono">{made.serial}</span>. Save it next to the key as <span className="font-mono">…-cert.pub</span>
          {"known_hosts" in made ? ", point sshd's HostCertificate at it, and give clients the known_hosts line." : "; ssh picks it up."}
        </p>
        <CopyLine label="the certificate" text={made.certificate} />
        {"known_hosts" in made && <CopyLine label="the known_hosts line" text={made.known_hosts} />}
        <button className={ghost} onClick={() => (setMade(null), setKey(""))}>
          Sign another
        </button>
      </div>
    );
  return (
    <form
      className="rise basis-full space-y-2 pt-1"
      onSubmit={(e) => {
        e.preventDefault();
        if (ok && !busy) void sign();
      }}
    >
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      {users && hostsToo && (
        <Segmented
          label="What it signs"
          value={kind}
          onChange={(v) => (setKind(v as "user" | "host"), setMade(null))}
          options={[
            { value: "user", label: <span className="px-1.5 text-[11.5px]">A login</span> },
            { value: "host", label: <span className="px-1.5 text-[11.5px]">A server</span> },
          ]}
        />
      )}
      <textarea
        autoFocus
        value={key}
        onChange={(e) => setKey(e.target.value)}
        rows={2}
        spellCheck={false}
        placeholder={kind === "user" ? "ssh-ed25519 AAAA… you@laptop (the .pub line)" : "ssh-ed25519 AAAA… root@db1 (/etc/ssh/ssh_host_ed25519_key.pub)"}
        aria-label="The public key line"
        aria-invalid={!!problem}
        aria-describedby={problem ? `${ca.id}-key-problem` : undefined}
        className={`${textareaField} font-mono text-[11px]`}
      />
      {problem && (
        <p id={`${ca.id}-key-problem`} role="alert" className="text-[11.5px] text-danger">
          {problem}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-2">
        {kind === "user" ? (
          <>
            <span className="text-[12px] text-muted">Logins</span>
            {ca.principals.map((p) => (
              <button
                key={p}
                type="button"
                aria-pressed={logins.includes(p)}
                onClick={() => setLogins((l) => (l.includes(p) ? l.filter((x) => x !== p) : [...l, p]))}
                className="inline-flex h-6 items-center rounded-md border border-line px-2 font-mono text-[11.5px] text-muted transition-colors hover:border-line-2 hover:text-fg aria-pressed:border-accent/50 aria-pressed:bg-accent/10 aria-pressed:text-fg"
              >
                {p}
              </button>
            ))}
            <label className="ml-2 flex items-center gap-1.5 whitespace-nowrap text-[12px] text-muted">
              for
              <input type="number" min={1} max={ca.max_hours * 60} value={minutes} onChange={(e) => setMinutes(Number(e.target.value))} className={`${field} h-7 w-20 font-mono text-[12px]`} aria-label="Minutes" />
              minutes
            </label>
          </>
        ) : (
          <>
            <input value={hosts} onChange={(e) => setHosts(e.target.value)} placeholder={`db1.${ca.host_domains?.[0] ?? "svc.internal"}`} spellCheck={false} aria-label="Its names" className={`${field} h-7 min-w-56 flex-1 font-mono text-[12px]`} />
            <label className="flex items-center gap-1.5 whitespace-nowrap text-[12px] text-muted">
              for
              <input type="number" min={1} max={ca.max_host_days} value={days} onChange={(e) => setDays(Number(e.target.value))} className={`${field} h-7 w-16 font-mono text-[12px]`} aria-label="Days" />
              days
            </label>
          </>
        )}
        <button type="submit" className={`${primary} ml-auto`} disabled={!ok || busy}>
          {busy ? "Signing…" : "Sign"}
        </button>
      </div>
    </form>
  );
}

function CopyLine({ label, text }: { label: string; text: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex items-center gap-2">
      <code title={text} className="min-w-0 flex-1 truncate rounded-md border border-line px-2 py-1 font-mono text-[11px]">
        {text}
      </code>
      <button
        type="button"
        className={button}
        onClick={() =>
          void copyOrSay(text).then((done) => {
            if (!done) return;
            setCopied(true);
            setTimeout(() => setCopied(false), 1200);
          })
        }
        aria-label={`Copy ${label}`}
      >
        {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      </button>
    </div>
  );
}
