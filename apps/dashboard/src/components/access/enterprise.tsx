import { Building2 } from "lucide-react";
import { useEffect, useState } from "react";
import {
  accessApi,
  catalogFor,
  idpFromForm,
  KEEP_OLD,
  presetRules,
  rulesMissing,
  publicJwk,
  type Catalog,
  type Enterprise,
  type EnterpriseApp,
  type EnterpriseIdp,
  type Rule,
} from "@/lib/access-api";
import { changeIdps, sameIdp, withIdp } from "@/lib/access-idps";
import { accountsApi, type SsoConnection } from "@/lib/accounts-api";
import { errorText } from "@/lib/error-text";
import { toDo } from "@/lib/reauth";
import { btn, Confirm, CopyButton, enterSubmits, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { Builder } from "./builder";
import { relative, Unread } from "./shell";
import { hidesFrom } from "./use-access";
import { confirmAction } from "@/components/confirm-dialog";
import { useShownOnce } from "../resource/here";

/**
 * Enterprise sign-in (docs/permissions.md, "Enterprise identity providers"): the identity
 * providers roll trusts to vouch for its people, and the apps they may vouch for. An app trades a
 * provider's ID-JAG for a token acting as the person, with no consent screen. The operator's only:
 * hidden when the config doesn't answer.
 */
/** Claude's public client metadata document; its confidential one is `${CLAUDE_CLIENT}/confidential_client`. */
const CLAUDE_CLIENT = "https://claude.ai/oauth/mcp-oauth-client-metadata";

export function EnterprisePanel() {
  const [e, setE] = useState<Enterprise | null>(null);
  const [unread, setUnread] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = async () => {
    try {
      setE(await accessApi.enterprise());
      setUnread(null);
    } catch (err) {
      setE(null);
      setUnread(hidesFrom(err) ? null : errorText(err));
    }
  };
  useEffect(() => {
    void load();
  }, []);
  if (!e) return <Unread reads={[{ what: "enterprise sign-in", error: unread, refresh: load }]} />;
  const saveIdps = async (change: (now: EnterpriseIdp[]) => EnterpriseIdp[]) => {
    setError(null);
    try {
      setE(await changeIdps(change));
      return true;
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      // What's there now, which may be why.
      void load();
      return false;
    }
  };
  return (
    <Panel title="Enterprise sign-in">
      <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">
        Your company&apos;s identity provider (Okta&apos;s Cross App Access, MCP&apos;s enterprise-managed authorization) decides which of its
        people may use an app with roll. The app trades the provider&apos;s assertion for an hour&apos;s token acting as the person: no
        consent screen, never more than their account reaches, and revoking their connection here keeps them out.
      </p>
      <Providers idps={e.idps} audience={e.audience} save={saveIdps} />
      <Apps apps={e.apps} tokenEndpoint={e.token_endpoint} refresh={load} hasIdp={e.idps.length > 0} idps={e.idps} />
      {error && (
        <div className="px-5 pb-4">
          <ErrorNote error={error} />
        </div>
      )}
    </Panel>
  );
}

function Providers({ idps, audience, save }: { idps: EnterpriseIdp[]; audience: string; save: (change: (now: EnterpriseIdp[]) => EnterpriseIdp[]) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false);
  const { copied, copy } = useCopy();
  return (
    <section className="border-b border-line">
      <div className="flex items-center gap-3 px-5 pt-4 text-[12px]">
        <span className="font-medium text-fg">Identity providers</span>
        <span className="flex min-w-0 items-center gap-1 text-subtle">
          audience <code title={audience} className="truncate font-mono">{audience}</code>
          <CopyButton id="enterprise-audience" text={audience} copied={copied} onCopy={copy} />
        </span>
        <span className="flex-1" />
        {!adding && (
          <button onClick={() => setAdding(true)} className={btn}>
            Trust a provider
          </button>
        )}
      </div>
      {adding && (
        <NewIdp
          onCancel={() => setAdding(false)}
          onAdd={async (idp) => {
            const ok = await save((now) => withIdp(now, idp, idps));
            if (ok) setAdding(false);
            return ok;
          }}
        />
      )}
      {idps.length === 0 && !adding ? (
        <div className="flex items-center gap-3 px-5 py-4 text-[12px] text-subtle">
          <Building2 className="size-4" strokeWidth={1.5} />
          None trusted: no provider can sign anyone in.
        </div>
      ) : (
        <ul className="divide-y divide-line pt-2">
          {idps.map((i) => (
            <li key={`${i.issuer} ${i.tenant ?? ""}`} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 py-2.5 text-[12px]">
              <span className="font-medium">{i.name ?? i.issuer.replace(/^https:\/\//, "")}</span>
              <code className="font-mono text-subtle">{i.issuer}</code>
              <span className="text-muted">
                {(i.matching ?? "email") !== "email" ? "names roll accounts (usr_…)" : i.sso ? "people at its SSO connection's verified domains" : `people at ${(i.domains ?? []).join(", ")}`}
              </span>
              {i.admins && <span className="text-accent">signs in admins</span>}
              {i.tenant && <span className="text-subtle">tenant <code className="font-mono">{i.tenant}</code></span>}
              {i.jwks && <span className="text-subtle">keys pinned</span>}
              {i.express && <span className="text-subtle">added by Claude&apos;s express setup</span>}
              <span className="flex-1" />
              <button
                onClick={async () => {
                  if (await confirmAction(`Stop trusting ${i.name ?? i.issuer.replace(/^https:\/\//, "")}? Its people can't sign in through it any more.`, { action: "Stop trusting" })) void save((now) => now.filter((x) => !sameIdp(x, i)));
                }}
                className="text-muted hover:text-danger"
              >
                Stop trusting
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function NewIdp({ onAdd, onCancel }: { onAdd: (idp: EnterpriseIdp) => Promise<boolean>; onCancel: () => void }) {
  const [f, setF] = useState({ issuer: "", name: "", matching: "email" as "email" | "aud_sub", domains: "", jwks: "", admins: false, tenant: "", sso: "" });
  const [busy, setBusy] = useState(false);
  // People's SSO connections: the same provider, set up once (its issuer and proven domains).
  const [connections, setConnections] = useState<SsoConnection[]>([]);
  useEffect(() => {
    accountsApi.ssoConnections().then(setConnections, () => setConnections([]));
  }, []);
  const tie = (id: string) => {
    const c = connections.find((x) => x.id === id);
    setF(c ? { ...f, sso: c.id, issuer: c.issuer, name: f.name || c.name, domains: "" } : { ...f, sso: "" });
  };
  const parsed = idpFromForm(f);
  const problem = "problem" in parsed ? parsed.problem : null;
  const set = (k: keyof typeof f) => (ev: { target: { value: string } }) => setF({ ...f, [k]: ev.target.value });
  const add = async () => {
    if (!("idp" in parsed)) return;
    setBusy(true);
    await onAdd(parsed.idp);
    setBusy(false);
  };
  return (
    // Enter in a field adds the provider, as the button does.
    <div className="rise space-y-4 p-5" onKeyDown={enterSubmits(!busy && !problem, () => void add())}>
      {connections.length > 0 && (
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">The same provider as people&apos;s single sign-on (its issuer, and the domains its DNS records proved)</span>
          <select value={f.sso} onChange={(ev) => tie(ev.target.value)} className={`${input} w-full sm:w-1/2`}>
            <option value="">No: set it up here</option>
            {connections.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name} ({c.verified.length ? c.verified.join(", ") : "no domain proven yet"})
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="grid gap-4 sm:grid-cols-2">
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">Issuer</span>
          <input autoFocus value={f.issuer} onChange={set("issuer")} readOnly={!!f.sso} placeholder="https://acme.okta.com" spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
        </label>
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">Name</span>
          <input value={f.name} onChange={set("name")} placeholder="Okta" maxLength={64} className={`${input} w-full`} />
        </label>
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">How a person is found</span>
          <select value={f.matching} onChange={set("matching")} className={`${input} w-full`}>
            <option value="email">By their verified email</option>
            <option value="aud_sub">The provider names their roll account</option>
          </select>
        </label>
        {!f.sso && (
          <label className="block space-y-1.5">
            <span className="block text-[12px] text-subtle">Email domains it vouches for</span>
            <input value={f.domains} onChange={set("domains")} placeholder="acme.com, acme.co.uk" spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
          </label>
        )}
      </div>
      <label className="block space-y-1.5">
        <span className="block text-[12px] text-subtle">Tenant (only for an issuer many companies share: the one tenant roll trusts there)</span>
        <input value={f.tenant} onChange={set("tenant")} placeholder="its tenant id" spellCheck={false} className={`${input} w-full font-mono text-[12px] sm:w-1/2`} />
      </label>
      <label className="block space-y-1.5">
        <span className="block text-[12px] text-subtle">Pinned keys (optional: its JWKS, for a provider roll can&apos;t reach; otherwise read from its metadata)</span>
        <textarea value={f.jwks} onChange={set("jwks")} rows={2} spellCheck={false} placeholder='{"keys": [...]}' className={`${input} w-full resize-y font-mono text-[12px]`} />
      </label>
      <label className="flex items-start gap-2 text-[12px] text-muted">
        <input type="checkbox" checked={f.admins} onChange={(ev) => setF({ ...f, admins: ev.target.checked })} className="mt-0.5" />
        <span>
          It may sign in roll&apos;s admins too. They act as the operator, and the provider&apos;s sign-in replaces roll&apos;s own second factor
          for them.
        </span>
      </label>
      <div className="flex items-center gap-3">
        <button onClick={add} disabled={busy || !!problem} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : "Trust it"}
        </button>
        <button onClick={onCancel} className={btn}>
          Cancel
        </button>
        {problem && <span className="text-[12px] text-subtle">{problem}</span>}
      </div>
    </div>
  );
}

function Apps({ apps, tokenEndpoint, refresh, hasIdp, idps }: { apps: EnterpriseApp[]; tokenEndpoint: string; refresh: () => Promise<void>; hasIdp: boolean; idps: EnterpriseIdp[] }) {
  const [making, setMaking] = useState(false);
  const [made, setMade] = useShownOnce<EnterpriseApp & { client_secret?: string }>("the new app's secret");
  // One app's action open at a time: its rules, a new credential, or removing it.
  const [open, setOpen] = useState<{ id: string; what: "rules" | "rotate" | "remove" } | null>(null);
  const removing = open?.what === "remove" ? open.id : null;
  const setRemoving = (id: string | null) => setOpen(id ? { id, what: "remove" } : null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const remove = async (id: string) => {
    setBusy(true);
    setError(null);
    try {
      const r = await accessApi.removeEnterpriseApp(id);
      setNote(r.revoked ? `Removed; ${r.revoked} ${r.revoked === 1 ? "connection" : "connections"} revoked.` : "Removed.");
      setRemoving(null);
      if (made?.client_id === id) setMade(undefined);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section>
      <div className="flex items-center gap-3 px-5 pt-4 text-[12px]">
        <span className="font-medium text-fg">Apps</span>
        {note && <span className="text-subtle">{note}</span>}
        <span className="flex-1" />
        {!making && (
          <button onClick={() => (setMade(undefined), setNote(null), setMaking(true))} className={btn}>
            Register an app
          </button>
        )}
      </div>
      {made && <Made made={made} tokenEndpoint={tokenEndpoint} />}
      {making && (
        <NewApp
          idps={idps}
          onCancel={() => setMaking(false)}
          onMade={async (m) => {
            setMaking(false);
            setMade(m, { name: `The app ${m.name}`, unseen: m.client_secret ? "its secret" : "how it signs in", end: () => accessApi.removeEnterpriseApp(m.client_id).then(refresh) });
            await refresh();
          }}
        />
      )}
      {apps.length === 0 && !making && !made ? (
        <p className="px-5 py-4 text-[12px] text-subtle">
          None registered. {hasIdp ? "Register the app your provider vouches for: its client id goes in the provider's assertions." : "Trust a provider first, then register the apps it vouches for."}
        </p>
      ) : (
        <ul className="divide-y divide-line pt-2">
          {apps.map((a) => (
            <li key={a.client_id} className="px-5 py-2.5 text-[12px]">
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <span className="font-medium">{a.name}</span>
                <code className="font-mono text-subtle">{a.client_id}</code>
                <span className="text-muted">{a.metadata?.length ? "signs with its client metadata's keys" : a.signs_with_key ? "signs with a key" : "signs with a secret"}</span>
                <span className="text-subtle">{rulesSummary(a.rules)}</span>
                <span className="text-subtle">added {relative(a.created_at)}</span>
                {a.old_until && <span className="text-subtle">old secret stops {relative(a.old_until)}</span>}
                <span className="flex-1" />
                {open?.id !== a.client_id && (
                  <span className="flex items-center gap-3">
                    <button onClick={() => setOpen({ id: a.client_id, what: "rules" })} className="text-muted hover:text-fg">
                      Edit rules
                    </button>
                    {!a.metadata?.length && (
                      <button onClick={() => setOpen({ id: a.client_id, what: "rotate" })} className={a.leaked ? "font-medium text-danger" : "text-muted hover:text-fg"}>
                        Rotate
                      </button>
                    )}
                    <button onClick={() => setRemoving(a.client_id)} className="text-muted hover:text-danger">
                      Remove
                    </button>
                  </span>
                )}
              </div>
              {a.leaked && (
                <p className="mt-1 text-danger">
                  Its secret was {a.leaked}: roll dropped it and every token it got. People sign in through {a.name} again once you rotate it.
                </p>
              )}
              {open?.id === a.client_id && open.what === "rules" && (
                <EditRules
                  app={a}
                  onDone={async () => {
                    setOpen(null);
                    setNote(`${a.name}'s people have its new rules.`);
                    await refresh();
                  }}
                  onCancel={() => setOpen(null)}
                />
              )}
              {open?.id === a.client_id && open.what === "rotate" && <RotateApp app={a} refresh={refresh} onClose={() => setOpen(null)} />}
              {removing === a.client_id && (
                <div className="pt-3">
                  <Confirm word={a.name} action="Remove the app" busy={busy} onConfirm={() => void remove(a.client_id)} onCancel={() => setRemoving(null)}>
                    Every person&apos;s connection to {a.name} is revoked with it, and their tokens stop at once.
                  </Confirm>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
      {error && (
        <div className="px-5 pb-4">
          <ErrorNote error={error} />
        </div>
      )}
    </section>
  );
}

/** The app's rules in the builder: saved, every person's connection to it has them at once. */
function EditRules({ app, onDone, onCancel }: { app: EnterpriseApp; onDone: () => Promise<void>; onCancel: () => void }) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [rules, setRules] = useState<Rule[]>(app.rules);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    accessApi
      .catalog()
      .then(async (c) => setCatalog(catalogFor(c, await accessApi.me().catch(() => null))))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await toDo(`Change what ${app.name} may do`, () => accessApi.updateEnterpriseApp(app.client_id, { rules }));
      await onDone();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  if (!catalog) return error ? <div className="pt-3"><ErrorNote error={error} /></div> : null;
  return (
    <div className="rise space-y-4 pt-4">
      <Builder catalog={catalog} rules={rules} onChange={setRules} />
      <ErrorNote error={error} />
      <div className="flex items-center gap-3">
        <button onClick={save} disabled={busy || rules.length === 0} className={primary}>
          {busy ? <span className="shimmer">Saving…</span> : "Save rules"}
        </button>
        <button onClick={onCancel} className={btn}>
          Cancel
        </button>
        <span className="text-subtle">Every person&apos;s connection to {app.name} takes these at once, never past what their account reaches.</span>
      </div>
    </div>
  );
}

/** A new credential, the same client id: a pasted key, or a new secret shown once. */
function RotateApp({ app, refresh, onClose }: { app: EnterpriseApp; refresh: () => Promise<void>; onClose: () => void }) {
  const [key, setKey] = useState("");
  const [keep, setKeep] = useState(0);
  const [secret, setSecret] = useShownOnce<string>("the new secret");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const parsed = key.trim() ? publicJwk(key) : null;
  const problem = parsed && "problem" in parsed ? parsed.problem : null;
  // A leaked secret is never kept, and a key app has no secret to keep.
  const canKeep = !app.leaked && !app.signs_with_key;
  const rotate = async () => {
    setBusy(true);
    setError(null);
    try {
      const r = await toDo(`Make a new secret for ${app.name}`, () => accessApi.rotateEnterpriseApp(app.client_id, {
        public_jwk: parsed && "jwk" in parsed ? parsed.jwk : null,
        keep_old_for_s: canKeep ? KEEP_OLD[keep].s : 0,
      }));
      await refresh();
      if (r.client_secret) setSecret(r.client_secret);
      else onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  if (secret)
    return (
      <div className="rise space-y-2 pt-3">
        <span className="block text-subtle">New client secret: copy it now, it isn&apos;t shown again</span>
        <div className="flex items-center gap-1 rounded-lg border border-line-2 bg-raised px-3 py-2">
          <code className="min-w-0 flex-1 break-all font-mono">{secret}</code>
          <CopyButton id={`rotated-${app.client_id}`} text={secret} copied={copied} onCopy={copy} />
        </div>
        <button onClick={onClose} className={btn}>
          Done
        </button>
      </div>
    );
  return (
    <div className="rise space-y-3 pt-3">
      <textarea
        value={key}
        onChange={(e) => setKey(e.target.value)}
        rows={2}
        spellCheck={false}
        placeholder="A new public key (PEM or JWK), or leave empty for a new secret"
        className={`${input} w-full resize-y font-mono text-[12px]`}
      />
      <div className="flex flex-wrap items-center gap-3">
        {canKeep && (
          <label className="flex items-center gap-1.5 text-muted">
            The old secret
            <select value={keep} onChange={(e) => setKeep(Number(e.target.value))} className={`${input} text-[12px]`}>
              {KEEP_OLD.map((k, i) => (
                <option key={k.label} value={i}>
                  {k.label}
                </option>
              ))}
            </select>
          </label>
        )}
        <button onClick={rotate} disabled={busy || !!problem} className={primary}>
          {busy ? <span className="shimmer">Rotating…</span> : parsed && "jwk" in parsed ? "Rotate to this key" : "Rotate to a new secret"}
        </button>
        <button onClick={onClose} className={btn}>
          Cancel
        </button>
        {problem && <span className="text-subtle">{problem}</span>}
        {(!canKeep || keep === 0) && <span className="text-subtle">The tokens its people hold now stop; they sign in again through the provider.</span>}
      </div>
      <ErrorNote error={error} />
    </div>
  );
}

/** "read and write in code, read in secrets": the actions an app's rules allow, by product. */
function rulesSummary(rules: Rule[]): string {
  const by = new Map<string, Set<string>>();
  for (const r of rules) {
    const s = by.get(r.product) ?? new Set<string>();
    for (const [act, eff] of Object.entries(r.actions ?? {})) if (eff) s.add(act);
    by.set(r.product, s);
  }
  return [...by].map(([p, acts]) => `${[...acts].join(", ") || "nothing"} in ${p === "*" ? "every product" : p}`).join("; ");
}

function NewApp({ onMade, onCancel, idps }: { onMade: (m: EnterpriseApp & { client_secret?: string }) => Promise<void>; onCancel: () => void; idps: EnterpriseIdp[] }) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [name, setName] = useState("");
  const [rules, setRules] = useState<Rule[]>([]);
  const [preset, setPreset] = useState<string | null>("read-only");
  const [key, setKey] = useState("");
  const [claude, setClaude] = useState(false);
  // Providers besides Claude's own issuer that may vouch for it (an identity provider running
  // Claude's auto-connect, "IdP-managed"); Claude's issuers need no choosing.
  const others = idps.filter((i) => !i.issuer.startsWith("https://identity.anthropic.com/"));
  const [issuers, setIssuers] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    accessApi
      .catalog()
      .then(async (c) => {
        c = catalogFor(c, await accessApi.me().catch(() => null));
        setCatalog(c);
        const start = c.presets.find((p) => p.id === "read-only") ?? c.presets[0];
        if (start) setRules(presetRules(start));
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);
  const parsed = key.trim() && !claude ? publicJwk(key) : null;
  const missing = rulesMissing(rules, preset, catalog?.presets ?? []);
  const problems = [...(missing ? [missing] : []), ...(name.trim() ? [] : ["Name the app"]), ...(parsed && "problem" in parsed ? [parsed.problem] : [])];
  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const public_jwk = parsed && "jwk" in parsed ? parsed.jwk : null;
      const metadata = claude ? [CLAUDE_CLIENT, `${CLAUDE_CLIENT}/confidential_client`] : [];
      await onMade(await toDo(`Add ${name.trim()}`, () => accessApi.addEnterpriseApp({ name: name.trim(), rules, ...(public_jwk ? { public_jwk } : {}), ...(metadata.length ? { metadata, issuers } : {}) })));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  if (!catalog) return error ? <div className="p-5"><ErrorNote error={error} /></div> : null;
  return (
    <div className="rise space-y-4 p-5">
      <p className="text-[12px] text-muted">The most it may do for a person: never more than that person&apos;s own account reaches.</p>
      <Builder catalog={catalog} rules={rules} onChange={(r, p) => (setRules(r), setPreset(p))} start="read-only" />
      {/* Enter in the name creates it, as the button does; the rules builder's fields don't. */}
      <label className="block space-y-1.5" onKeyDown={enterSubmits(!busy && problems.length === 0, () => void create())}>
        <span className="block text-[12px] text-subtle">Name</span>
        <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="Claude, the support desk" maxLength={64} className={`${input} w-full sm:w-1/2`} />
      </label>
      <label className="flex items-start gap-2 text-[12px]">
        <input
          type="checkbox"
          checked={claude}
          onChange={(e) => {
            setClaude(e.target.checked);
            if (e.target.checked && !name.trim()) setName("Claude");
          }}
          className="mt-0.5"
        />
        <span>
          <span className="font-medium">Claude&apos;s auto-connect</span>
          <span className="block text-subtle">
            Claude presents its client metadata documents as the client and signs with their keys: roll holds no secret of it. Its
            organization&apos;s issuer (from Claude&apos;s auto-connect setup) goes under Providers.
          </span>
        </span>
      </label>
      {claude && others.length > 0 && (
        <fieldset className="space-y-1.5 text-[12px]">
          <legend className="text-subtle">Also from these providers (an identity provider running Claude&apos;s auto-connect); Claude&apos;s own issuer always may</legend>
          {others.map((i) => (
            <label key={i.issuer} className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={issuers.includes(i.issuer)}
                onChange={(e) => setIssuers((l) => (e.target.checked ? [...l, i.issuer] : l.filter((x) => x !== i.issuer)))}
              />
              <span>{i.name ?? i.issuer}</span>
              <code className="font-mono text-subtle">{i.issuer}</code>
            </label>
          ))}
        </fieldset>
      )}
      {!claude && (
      <label className="block space-y-1.5">
        <span className="block text-[12px] text-subtle">
          Public key (optional: the app signs private_key_jwt with it; an Ed25519 or P-256 PEM, or a JWK). Without one, roll makes a secret and
          shows it once.
        </span>
        <textarea
          value={key}
          onChange={(e) => setKey(e.target.value)}
          rows={3}
          spellCheck={false}
          placeholder={"-----BEGIN PUBLIC KEY-----\n…\n-----END PUBLIC KEY-----"}
          className={`${input} w-full resize-y font-mono text-[12px]`}
        />
      </label>
      )}
      <ErrorNote error={error} />
      <div className="flex items-center gap-3">
        <button onClick={create} disabled={busy || problems.length > 0} className={primary}>
          {busy ? <span className="shimmer">Registering…</span> : claude ? "Register Claude" : parsed && "jwk" in parsed ? "Register with this key" : "Register with a secret"}
        </button>
        <button onClick={onCancel} className={btn}>
          Cancel
        </button>
        {problems.length > 0 && <span className="text-[12px] text-subtle">{problems[0]}</span>}
      </div>
    </div>
  );
}

function Made({ made, tokenEndpoint }: { made: EnterpriseApp & { client_secret?: string }; tokenEndpoint: string }) {
  const { copied, copy } = useCopy();
  const field = (label: string, id: string, text: string) => (
    <div className="space-y-1">
      <span className="block text-[12px] text-subtle">{label}</span>
      <div className="flex items-center gap-1 rounded-lg border border-line-2 bg-raised px-3 py-2">
        <code className="min-w-0 flex-1 break-all font-mono text-[12px]">{text}</code>
        <CopyButton id={id} text={text} copied={copied} onCopy={copy} />
      </div>
    </div>
  );
  return (
    <div className="rise space-y-3 p-5">
      <p className="text-[13px] font-medium">{made.name} is registered</p>
      <div className="grid gap-3 sm:grid-cols-2">
        {field("Client id (the provider puts it in the assertion's client_id)", "enterprise-client-id", made.client_id)}
        {field("Token endpoint", "enterprise-token-endpoint", tokenEndpoint)}
      </div>
      {made.client_secret && field("Client secret: copy it now, it isn't shown again", "enterprise-client-secret", made.client_secret)}
      {made.metadata?.length ? (
        <p className="text-[12px] text-muted">
          Next: copy the Issuer URL from Claude&apos;s auto-connect setup for this connector into Providers, with the email domains your people
          sign in to Claude with, then run Claude&apos;s connection test. Claude finds each person by their account&apos;s email.
        </p>
      ) : (
      <p className="text-[12px] text-muted">
        The app sends the provider&apos;s ID-JAG as <code className="font-mono">assertion</code> with{" "}
        <code className="font-mono">grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer</code>, authenticating as itself
        {made.client_secret ? " with this secret." : " with a JWT its key signed."}
      </p>
      )}
    </div>
  );
}
