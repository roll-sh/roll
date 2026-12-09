import { ExternalLink, Globe, Lock, Pencil, RefreshCw, ShieldAlert, Trash2 } from "lucide-react";
import { useState, type ReactNode } from "react";
import { appsApi, refused, type DnsAt, type DnsProvider, type Domain, type Environment } from "@/lib/apps-api";
import { btn, CopyButton, input, panel, primary, useCopy } from "../ui";
import { SureButton, type Runner } from "./shared";

/** Where a domain's TXT challenge goes: a wildcard's on the name under it (as the server checks). */
const challengeName = (host: string) => `_roll-challenge.${host.replace(/^\*\./, "")}`;

const STATUS: Record<Domain["status"], { label: string; dot: string }> = {
  pending: { label: "Waiting for DNS", dot: "bg-accent pulse-dot" },
  issuing: { label: "Issuing certificate", dot: "bg-accent pulse-dot" },
  active: { label: "Active", dot: "bg-ok" },
  failed: { label: "Failed", dot: "bg-danger" },
};

/** The certificate next to a custom domain (nothing where certificates aren't issued). */
const TLS: Record<Exclude<Domain["tls"], "none">, { label: string; icon: typeof Lock; tone: string }> = {
  pending: { label: "Certificate pending", icon: Lock, tone: "text-subtle" },
  issued: { label: "Certificate issued", icon: Lock, tone: "text-muted" },
  failed: { label: "Certificate failed", icon: ShieldAlert, tone: "text-danger" },
};

function TlsBadge({ d }: { d: Domain }) {
  if (d.tls === "none") return null;
  const t = TLS[d.tls];
  const Icon = t.icon;
  return (
    <span className={`inline-flex items-center gap-1 text-[12px] ${t.tone}`} title={d.tls_error ?? undefined}>
      <Icon className="size-3" strokeWidth={1.5} />
      {t.label}
    </span>
  );
}

/** The generated hostname, then custom domains: their DNS record, Verify and Remove. */
/** A custom domain's own port (Railway's target port): an admin UI beside the app. Saved on
 *  Enter or when it loses focus; empty is the service's own port. */
function PortField({ port, busy, onSave }: { port?: number; busy: boolean; onSave: (p: number | null) => unknown }) {
  const [v, setV] = useState(port ? String(port) : "");
  const save = () => {
    const n = v.trim() ? Number(v) : null;
    if ((n ?? undefined) === port || (n !== null && !(Number.isInteger(n) && n >= 1 && n <= 65535))) return;
    void onSave(n);
  };
  return (
    <label className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
      On the app's port
      <input
        value={v}
        inputMode="numeric"
        placeholder="its own"
        disabled={busy}
        onChange={(e) => setV(e.target.value.replace(/\D/g, ""))}
        onBlur={save}
        onKeyDown={(e) => e.key === "Enter" && save()}
        className="h-7 w-20 rounded-md border border-line bg-panel px-2 font-mono text-[12px] outline-none"
        aria-label="The app's port this domain goes to"
      />
      {port ? <span className="text-subtle">from the deploy after it was set</span> : null}
    </label>
  );
}

/** A zone's apex (`example.com`, `example.co.uk`), as the server tells a TXT-proved one: its
 *  `www.` is the pair Vercel and Render offer with it. */
const SECOND_LEVEL = ["co", "com", "org", "net", "ac", "gov", "edu"];
const isApex = (h: string) => {
  const labels = h.split(".");
  return labels.length === 2 || (labels.length === 3 && SECOND_LEVEL.includes(labels[1]!));
};
/** The other half of `example.com` / `www.example.com`, when `h` is one of them. */
export const wwwPair = (h: string): string | null => (h.startsWith("www.") && isApex(h.slice(4)) ? h.slice(4) : !h.startsWith("*.") && isApex(h) ? `www.${h}` : null);

export function DomainsTab({ service, env, runner }: { service: string; env: Environment; runner: Runner }) {
  const [host, setHost] = useState("");
  // Its www pair, added beside it and redirecting to it (Vercel's and Render's).
  const [pairToo, setPairToo] = useState(true);
  // Renaming the generated name: what's typed, while the field is open.
  const [rename, setRename] = useState<string | null>(null);
  const [renamed, setRenamed] = useState(false);
  // A name another environment holds, offered to claim (its add answered so).
  const [claiming, setClaiming] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const generated = env.url ? new URL(env.url).hostname : null;
  const [label, suffix] = generated ? [generated.split(".")[0]!, generated.slice(generated.indexOf("."))] : ["", ""];
  const nameOk = rename !== null && /^(?!.*--)[a-z0-9][a-z0-9-]{1,54}[a-z0-9]$/.test(rename);
  const saveName = async () => {
    if (rename === null || rename === label) return setRename(null);
    if (await runner.run("hostname", () => appsApi.putEnvironment(service, env.name, { hostname: rename }))) {
      setRename(null);
      setRenamed(true);
    }
  };
  const roll = env.domains.filter((d) => d.kind === "roll");
  const custom = env.domains.filter((d) => d.kind === "custom");
  // Where a domain may redirect: the environment's hostnames that serve it.
  const targets = env.domains.filter((d) => d.status === "active");
  const valid = /^(?=.{1,253}$)([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(host.trim());

  const h = host.trim();
  const pair = valid ? wwwPair(h) : null;
  const pairNew = pair && !env.domains.some((d) => d.hostname === pair) ? pair : null;
  const add = async () => {
    setClaiming(null);
    const done = await runner.run("domain", async () => {
      await appsApi.addDomain(service, env.name, h).catch((e: unknown) => {
        if (refused(e, "domain_held")) setClaiming(h);
        throw e;
      });
      if (pairNew && pairToo) {
        await appsApi.addDomain(service, env.name, pairNew);
        await appsApi.redirectDomain(service, env.name, pairNew, h);
      }
      return true;
    });
    if (done) setHost("");
  };

  return (
    <div className="space-y-6">
      <section className={panel}>
        <div className="flex min-h-14 items-center justify-between border-b border-line px-5 py-3">
          <h2 className="text-[15px] font-medium">roll domain</h2>
          {generated && rename === null && (
            <button type="button" className={btn} onClick={() => setRename(label)} title="Change its name on the roll domain">
              <Pencil className="size-3.5" /> Change
            </button>
          )}
        </div>
        {rename !== null && (
          <form
            className="rise flex flex-wrap items-center gap-2 border-b border-line px-5 py-3"
            onSubmit={(e) => {
              e.preventDefault();
              void saveName();
            }}
          >
            <div className="flex min-w-0 flex-1 items-center">
              <input autoFocus value={rename} onChange={(e) => setRename(e.target.value.toLowerCase())} aria-label="Name on the roll domain" spellCheck={false} className={`${input} min-w-0 flex-1 !rounded-r-none font-mono text-[12.5px]`} />
              <span className="flex h-8 items-center rounded-r-md border border-l-0 border-line-2 px-2 font-mono text-[12.5px] text-subtle">{suffix}</span>
            </div>
            <button type="submit" className={primary} disabled={!nameOk || runner.busy !== null}>
              {runner.busy === "hostname" ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
            <button type="button" className={btn} onClick={() => setRename(null)}>
              Cancel
            </button>
            <p className="w-full text-[12px] text-subtle">
              {nameOk || rename === "" ? `${label}${suffix} stops answering at once; anyone can take it after.` : "3–56 of a–z, 0–9 and -, not starting or ending with -, without --."}
            </p>
          </form>
        )}
        {renamed && <p className="border-b border-line px-5 py-3 text-[12.5px] text-muted">Renamed. Redeploy to give the app its new <code className="font-mono text-fg">ROLL_PUBLIC_URL</code>.</p>}
        {roll.length === 0 && !env.url && <p className="px-5 py-4 text-[13px] text-muted">The environment gets its URL with its first deploy.</p>}
        <ul className="divide-y divide-line">
          {(roll.length ? roll.map((d) => `https://${d.hostname}`) : env.url ? [env.url] : []).map((url) => (
            <li key={url} className="flex items-center gap-3 px-5 py-3">
              <Globe className="size-3.5 text-subtle" />
              <a href={url} target="_blank" rel="noreferrer" className="min-w-0 flex-1 truncate font-mono text-[12.5px] leading-6 text-accent hover:underline">
                {url.replace(/^https?:\/\//, "")}
              </a>
              <CopyButton id={url} text={url} copied={copied} onCopy={copy} />
            </li>
          ))}
        </ul>
      </section>

      <section className={panel}>
        <div className="flex min-h-14 items-center justify-between border-b border-line px-5 py-3">
          <h2 className="text-[15px] font-medium">Custom domains</h2>
        </div>
        <ul className="divide-y divide-line">
          {custom.length === 0 && <li className="px-5 py-4 text-[13px] text-muted">None yet. Add one, then point it at this service.</li>}
          {custom.map((d) => {
            const s = STATUS[d.status];
            return (
              <li key={d.hostname} className="space-y-3 px-5 py-4">
                <div className="flex flex-wrap items-center gap-3">
                  <a href={`https://${d.hostname}`} target="_blank" rel="noreferrer" className="inline-flex min-h-6 items-center gap-1 font-mono text-[13px] hover:underline">
                    {d.hostname} <ExternalLink className="size-3.5 text-subtle" />
                  </a>
                  <span className="inline-flex items-center gap-1.5 text-[12px] text-muted">
                    <i className={`size-1.5 rounded-full ${s.dot}`} />
                    {s.label}
                  </span>
                  <TlsBadge d={d} />
                  <span className="ml-auto flex gap-2">
                    {d.status !== "active" && (
                      <button className={btn} disabled={runner.busy !== null} onClick={() => runner.run(`verify:${d.hostname}`, () => appsApi.verifyDomain(service, env.name, d.hostname))}>
                        <RefreshCw className={`size-3.5 ${runner.busy === `verify:${d.hostname}` ? "animate-spin motion-reduce:animate-none" : ""}`} /> Verify
                      </button>
                    )}
                    <SureButton
                      className={btn}
                      disabled={runner.busy !== null}
                      sure="Sure? It stops answering"
                      onSure={() => runner.run(`remove:${d.hostname}`, () => appsApi.removeDomain(service, env.name, d.hostname))}
                    >
                      <Trash2 className="size-3.5" /> Remove
                    </SureButton>
                  </span>
                </div>
                {d.status === "active" && (
                  <label className="flex flex-wrap items-center gap-2 text-[12px] text-muted">
                    {d.redirect_to ? "Redirects (308) to" : "Serves the app, or redirects to"}
                    <select
                      value={d.redirect_to ?? ""}
                      disabled={runner.busy !== null}
                      onChange={(e) => runner.run(`redirect:${d.hostname}`, () => appsApi.redirectDomain(service, env.name, d.hostname, e.target.value || null))}
                      className="h-7 rounded-md border border-line bg-panel px-2 font-mono text-[12px] outline-none"
                      aria-label={`Where ${d.hostname} goes`}
                    >
                      <option value="">serve the app</option>
                      {targets
                        .filter((t) => t.hostname !== d.hostname && !t.redirect_to)
                        .map((t) => (
                          <option key={t.hostname} value={t.hostname}>
                            {t.hostname}
                          </option>
                        ))}
                    </select>
                  </label>
                )}
                {d.kind === "custom" && d.status === "active" && !d.redirect_to && env.egress?.mode !== "roll" && (
                  <PortField key={`${d.hostname}:${d.port ?? ""}`} port={d.port} busy={runner.busy !== null} onSave={(p) => runner.run(`port:${d.hostname}`, () => appsApi.domainPort(service, env.name, d.hostname, p))} />
                )}
                {d.error && <p className="text-[12px] text-danger">{d.error}</p>}
                {d.kind === "custom" && d.status !== "active" && (
                  <p className="text-[12px] text-subtle">
                    {(() => {
                      // Unverified custom domains are removed 7 days after they're added (the name is someone's to claim).
                      const days = Math.ceil((d.created_at + 7 * 86_400_000 - Date.now()) / 86_400_000);
                      return days > 1 ? `Removed in ${days} days unless its DNS checks out.` : "Removed within a day unless its DNS checks out.";
                    })()}
                  </p>
                )}
                {d.status === "active" && d.tls !== "issued" && d.tls_error && (
                  <p className={`text-[12px] ${d.tls === "failed" ? "text-danger" : "text-subtle"}`}>{d.tls_error}</p>
                )}
                {d.status !== "active" && (
                  <div className="overflow-hidden rounded-lg border border-line bg-bg">
                    <div className="scroll-fade-x overflow-x-auto">
                      <table className="w-full font-mono text-[11.5px]">
                        <thead className="text-left text-subtle">
                          <tr>
                            {["type", "name", "value", ""].map((h) => (
                              <th key={h} className="border-b border-line px-3 py-1.5 font-normal">
                                {h}
                              </th>
                            ))}
                          </tr>
                        </thead>
                        <tbody>
                          {d.record !== "txt" && <Record type="CNAME" name={d.hostname} value={d.target} copied={copied} copy={copy} />}
                          {d.record !== "cname" && d.token && (
                            <Record type="TXT" name={challengeName(d.hostname)} value={d.token} copied={copied} copy={copy} />
                          )}
                        </tbody>
                      </table>
                    </div>
                  </div>
                )}
                {d.status !== "active" && (
                  <p className="text-[12px] text-subtle">
                    {d.record === "both"
                      ? "Add both records with your DNS provider, then Verify: the CNAME routes the domain to roll, the TXT record proves it's yours. The certificate is issued once they resolve."
                      : "Add the CNAME with your DNS provider, then Verify. At a zone's apex, where a CNAME isn't allowed, use your provider's ALIAS or flattening and add the TXT record. The certificate is issued once it resolves."}
                  </p>
                )}
                {d.kind === "custom" && d.status !== "active" && !d.hostname.startsWith("*.") && <AtProvider service={service} env={env.name} host={d.hostname} runner={runner} />}
              </li>
            );
          })}
        </ul>
        <form
          className="flex flex-wrap items-center gap-2 border-t border-line px-5 py-3"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) void add();
          }}
        >
          <input value={host} onChange={(e) => setHost(e.target.value.toLowerCase())} placeholder="www.example.com or *.example.com" className={`${input} min-w-0 flex-1 font-mono text-[12px]`} spellCheck={false} />
          <button type="submit" className={primary} disabled={!valid || runner.busy !== null}>
            Add domain
          </button>
          {pairNew && (
            <label className="flex w-full items-center gap-2 text-[12px] text-muted">
              <input type="checkbox" checked={pairToo} onChange={(e) => setPairToo(e.target.checked)} />
              Also add <span className="font-mono text-fg">{pairNew}</span>, redirecting to {h}
            </label>
          )}
        </form>
        {claiming && <ClaimDomain key={claiming} service={service} env={env.name} host={claiming} runner={runner} copied={copied} copy={copy} onDone={() => (setClaiming(null), setHost(""))} />}
      </section>
    </div>
  );
}

/** A name another environment holds, taken by proving it (Vercel's "linked to another team"):
 *  the TXT record to add, then a check that moves the domain here. */
function ClaimDomain({ service, env, host, runner, copied, copy, onDone }: { service: string; env: string; host: string; runner: Runner; copied: string | null; copy: (k: string, t: string) => void; onDone: () => void }) {
  const [txt, setTxt] = useState<{ name: string; value: string } | null>(null);
  const ask = () =>
    runner.run(`claim:${host}`, async () => {
      const r = await appsApi.claimDomain(service, env, host);
      if (r.claimed) onDone();
      else setTxt(r.txt);
    });
  return (
    <div className="space-y-2 border-t border-line px-5 py-3 text-[12.5px]">
      <p className="text-muted">
        {host} is another environment's. If its DNS is yours, prove it with a TXT record and take it: it stops answering there.
      </p>
      {txt && (
        <Records>
          <Record type="TXT" name={txt.name} value={txt.value} copied={copied} copy={copy} />
        </Records>
      )}
      <button type="button" className={btn} disabled={runner.busy !== null} onClick={() => void ask()}>
        {txt ? "Check it and take the domain" : "Claim it"}
      </button>
    </div>
  );
}

/** What each provider asks for: its fields (a `roll://` reference to a token, or the ids of
 *  what trusts roll's issuer), and what to tell the person about them. */
const PROVIDERS: { id: DnsProvider; label: string; fields: { key: string; label: string; placeholder: string; optional?: boolean }[]; hint: string }[] = [
  {
    id: "cloudflare",
    label: "Cloudflare",
    fields: [{ key: "cloudflare_token", label: "Cloudflare token's roll:// reference", placeholder: "roll://production/CLOUDFLARE_TOKEN" }],
    hint: "A roll secret holding a Cloudflare API token with Zone:DNS:Edit on this domain's zone, read as you for this once and never kept.",
  },
  {
    id: "route53",
    label: "Route 53",
    fields: [
      { key: "role_arn", label: "Role ARN", placeholder: "arn:aws:iam::123456789012:role/roll-dns" },
      { key: "hosted_zone_id", label: "Hosted zone id", placeholder: "Z0123456789ABC" },
    ],
    hint: "No key: the role trusts roll's issuer for this environment alone (audience roll-apps-dns and its exact subject) and may list and change the zone's records. Its session lasts this one call.",
  },
  {
    id: "clouddns",
    label: "Cloud DNS",
    fields: [
      { key: "workload_identity_provider", label: "Workload identity provider", placeholder: "projects/123456789/locations/global/workloadIdentityPools/roll/providers/roll-apps" },
      { key: "project", label: "Google Cloud project", placeholder: "acme-prod" },
      { key: "managed_zone", label: "Managed zone", placeholder: "acme-dev" },
      { key: "service_account", label: "Service account to act as", placeholder: "dns@acme-prod.iam.gserviceaccount.com (optional)", optional: true },
    ],
    hint: "No key: the pool's provider trusts roll's issuer for this environment alone (allowed audience roll-apps-dns, a condition on its subject), and that subject's principal (or the service account) may change the zone's records.",
  },
  {
    id: "digitalocean",
    label: "DigitalOcean",
    fields: [{ key: "digitalocean_token", label: "DigitalOcean token's roll:// reference", placeholder: "roll://production/DIGITALOCEAN_TOKEN" }],
    hint: "A roll secret holding a DigitalOcean API token with the domain scope, read as you for this once and never kept.",
  },
];

/** `…/configure`'s body for a provider's filled fields; none while one it needs is missing. */
function dnsAt(provider: DnsProvider, values: Record<string, string>): DnsAt | null {
  const p = PROVIDERS.find((p) => p.id === provider);
  if (!p) return null;
  const at: Record<string, string> = { provider };
  for (const f of p.fields) {
    const v = (values[f.key] ?? "").trim();
    // A token is only ever named by its reference.
    if (v ? f.key.endsWith("_token") && !v.startsWith("roll://") : !f.optional) return null;
    if (v) at[f.key] = v;
  }
  return at as DnsAt;
}

/** The records written at the customer's own DNS provider (Vercel's own DNS): with their token
 *  at Cloudflare and DigitalOcean (a `roll://` reference to it, read as the person for this one
 *  call, never kept), with no key at Route 53 and Cloud DNS (roll's issuer). */
function AtProvider({ service, env, host, runner }: { service: string; env: string; host: string; runner: Runner }) {
  const [open, setOpen] = useState(false);
  const [provider, setProvider] = useState<DnsProvider>("cloudflare");
  const [values, setValues] = useState<Record<string, string>>({});
  // Its name's A and AAAA records (the old host's) deleted for roll's CNAME.
  const [replace, setReplace] = useState(false);
  if (!open)
    return (
      <button type="button" className="min-h-6 text-[12px] text-accent hover:underline" onClick={() => setOpen(true)}>
        Its DNS is on Cloudflare, Route 53, Cloud DNS or DigitalOcean? Write the records there
      </button>
    );
  const p = PROVIDERS.find((p) => p.id === provider);
  if (!p) return null;
  const at = dnsAt(provider, values);
  return (
    <form
      className="flex flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (at) void runner.run(`dns:${host}`, () => appsApi.configureDomain(service, env, host, at, replace));
      }}
    >
      <select value={provider} onChange={(e) => setProvider(e.target.value as DnsProvider)} aria-label="DNS provider" className={`${input} w-36 text-[12px]`}>
        {PROVIDERS.map((p) => (
          <option key={p.id} value={p.id}>
            {p.label}
          </option>
        ))}
      </select>
      {p.fields.map((f) => (
        <input key={f.key} value={values[f.key] ?? ""} onChange={(e) => setValues({ ...values, [f.key]: e.target.value })} placeholder={f.placeholder} aria-label={f.label} spellCheck={false} className={`${input} min-w-64 flex-1 font-mono text-[12px]`} />
      ))}
      <button type="submit" className={btn} disabled={runner.busy !== null || !at}>
        {runner.busy === `dns:${host}` ? <span className="shimmer">Writing…</span> : "Write and verify"}
      </button>
      <label className="flex items-center gap-1.5 text-[12px] text-muted">
        <input type="checkbox" checked={replace} onChange={(e) => setReplace(e.target.checked)} />
        Replace its A and AAAA records
      </label>
      <span className="w-full text-[12px] text-subtle">
        {p.hint} A name still pointing at another host keeps its records unless you replace them.
        {provider !== "cloudflare" && " A zone's apex takes no CNAME there: use a name under it."}
      </span>
    </form>
  );
}

/** DNS records to add, each on one line (a name broken at its hyphens misreads), scrolling
 *  sideways with the fade when wider than the screen. */
export function Records({ children }: { children: ReactNode }) {
  return (
    <div className="overflow-hidden rounded-lg border border-line">
      <div className="scroll-fade-x overflow-x-auto">
        <table className="w-full whitespace-nowrap font-mono text-[12px]">
          <tbody>{children}</tbody>
        </table>
      </div>
    </div>
  );
}

export function Record({ type, name, value, copied, copy }: { type: string; name: string; value: string; copied: string | null; copy: (k: string, t: string) => void }) {
  return (
    <tr className="border-b border-line last:border-0">
      <td className="px-3 py-1.5 text-muted">{type}</td>
      <td className="px-3 py-1.5">{name}</td>
      <td className="px-3 py-1.5">
        {value}
      </td>
      <td className="w-8 px-2">
        <CopyButton id={`${type}:${name}`} text={value} copied={copied} onCopy={copy} />
      </td>
    </tr>
  );
}
