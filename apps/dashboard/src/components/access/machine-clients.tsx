import { Bot } from "lucide-react";
import { Suspense, useEffect, useState } from "react";
import {
  accessApi,
  catalogFor,
  EXPIRIES,
  githubIdentity,
  githubStep,
  KEEP_OLD,
  presetRules,
  rulesMissing,
  publicJwk,
  statusOf,
  trustedLabel,
  type Catalog,
  type MachineClient,
  type MadeMachineClient,
  type Rule,
} from "@/lib/access-api";
import { toDo } from "@/lib/reauth";
import { btn, CopyButton, enterSubmits, ErrorNote, input, Panel, primary, useCopy } from "../ui";
import { onDemand } from "../on-demand";

// The rules builder opens with a new client's form: loaded then (overview.tsx warms it too).
const Builder = onDemand(() => import("./builder").then((m) => m.Builder));
import { GrantRow } from "./overview";
import { relative } from "./shell";
import { useShownOnce } from "../resource/here";

/**
 * Machine clients (docs/permissions.md, "Machine clients"): automation with no person (CI, a
 * scheduled agent) that trades a JWT its key signed, or a secret, for an hour's token held to the
 * rules chosen here. The operator sees every one; a person signed in, their own, which act as them.
 * Hidden when the list doesn't answer (a token signed in).
 */
export function MachineClients({ clients, refresh }: { clients: MachineClient[]; refresh: () => Promise<void> }) {
  const [making, setMaking] = useState(false);
  const [made, setMade] = useShownOnce<MadeMachineClient>("the new machine client's secret");
  const live = clients.filter((c) => statusOf(c.grant) === "active");
  const done = async (m: MadeMachineClient) => {
    setMaking(false);
    setMade(m, { name: `The machine client ${m.grant.name}`, unseen: m.client_secret ? "its secret" : "how it signs in", end: () => accessApi.revoke(m.grant.id).then(refresh) });
    await refresh();
  };
  return (
    <Panel
      title="Machine clients"
      aside={
        <span className="flex items-center gap-3">
          {live.length > 0 && <span className="font-mono text-[12px] text-subtle">{live.length} live</span>}
          {!making && (
            <button onClick={() => (setMade(undefined), setMaking(true))} className={btn}>
              New machine client
            </button>
          )}
        </span>
      }
    >
      <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">
        Automation with no person (CI, a scheduled agent) signs in with OAuth client credentials: it trades CI&apos;s own OIDC token
        (GitHub Actions: nothing to store), a JWT signed with its key, or a secret, for an hour&apos;s token that can do only what its
        rules allow. Revoking one ends its tokens at once.
      </p>
      {made && <Made made={made} />}
      {making && <NewClient onMade={done} onCancel={() => setMaking(false)} />}
      {live.length === 0 && !making && !made && (
        <div className="flex items-center gap-3 px-5 py-4 text-[12px] text-subtle">
          <Bot className="size-4" strokeWidth={1.5} />
          None yet. CI&apos;s own identity or a key is better than a secret: roll keeps nothing secret for either.
        </div>
      )}
      <ul className="divide-y divide-line">
        {live.map((c) => (
          <li key={c.client_id}>
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-[12px]">
              <span className="min-w-0 font-mono [overflow-wrap:anywhere] text-subtle">{c.client_id}</span>
              <span className="text-subtle">{c.last_sign_in ? `signed in ${relative(c.last_sign_in)}` : "never signed in"}</span>
              {c.trusts && <span className="min-w-0 [overflow-wrap:anywhere] text-muted">{trustedLabel(c.trusts)}</span>}
              {/* One that trusts CI's identity rotates too: the checkup's fix for an identity refused at sign-in. */}
              <RotateClient client={c} refresh={refresh} />
            </div>
            <ul>
              <GrantRow g={c.grant} refresh={refresh} kindLabel={c.trusts ? "trusts CI's identity" : c.signs_with_key ? "signs with a key" : "signs with a secret"} />
            </ul>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

/**
 * A new credential, the same client id: a pasted key, or a new secret shown once. The old one
 * stops now (with the tokens it got) or keeps working a while, as a token's rotation does.
 */
function RotateClient({ client, refresh }: { client: MachineClient; refresh: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const [keep, setKeep] = useState(0);
  // What it rotates to: a new secret, a key, or CI's own identity (the checkup's fix).
  const [to, setTo] = useState<"github" | "key" | "secret">("github");
  const [key, setKey] = useState("");
  const [repo, setRepo] = useState("");
  const [ref, setRef] = useState("refs/heads/main");
  const [secret, setSecret] = useShownOnce<string>("the new secret");
  const [error, setError] = useState<string | null>(null);
  const { copied, copy } = useCopy();
  const parsed = to === "key" && key.trim() ? publicJwk(key) : null;
  const github = to === "github" ? githubIdentity(repo, ref) : null;
  const problem = (parsed && "problem" in parsed && parsed.problem) || (github && "problem" in github && github.problem) || (to === "key" && !key.trim() ? "Paste the new public key" : null);
  const rotate = async () => {
    setError(null);
    try {
      const r = await toDo(`Make a new secret for ${client.grant.name}`, () => accessApi.rotateMachineClient(client.client_id, {
        public_jwk: parsed && "jwk" in parsed ? parsed.jwk : null,
        oidc: github && "identity" in github ? github.identity : null,
        keep_old_for_s: KEEP_OLD[keep].s,
      }));
      setSecret(r.client_secret ?? undefined);
      setOpen(false);
      setKey("");
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  if (secret)
    return (
      <span className="rise flex min-w-0 flex-1 items-center gap-2">
        <span className="text-muted">New secret, shown once:</span>
        <code className="min-w-0 flex-1 break-all font-mono">{secret}</code>
        <CopyButton id={`rotated-${client.client_id}`} text={secret} copied={copied} onCopy={copy} />
      </span>
    );
  if (!open)
    return (
      <button onClick={() => setOpen(true)} className="text-muted hover:text-fg">
        Rotate
      </button>
    );
  return (
    <span className="rise flex min-w-0 flex-1 flex-wrap items-center gap-2">
      <select value={to} onChange={(e) => setTo(e.target.value as typeof to)} aria-label="Rotate to" className={`${input} text-[12px]`}>
        <option value="github">To GitHub Actions</option>
        <option value="key">To a new key</option>
        <option value="secret">To a new secret</option>
      </select>
      {to === "github" && (
        <>
          <input value={repo} onChange={(e) => setRepo(e.target.value)} placeholder="owner/repo" spellCheck={false} className={`${input} w-40 font-mono text-[12px]`} />
          <input value={ref} onChange={(e) => setRef(e.target.value)} placeholder="any ref" spellCheck={false} className={`${input} w-40 font-mono text-[12px]`} />
        </>
      )}
      {to === "key" && (
        <textarea
          value={key}
          onChange={(e) => setKey(e.target.value)}
          rows={1}
          spellCheck={false}
          placeholder="The new public key (PEM or JWK)"
          className={`${input} min-w-64 flex-1 resize-y font-mono text-[12px]`}
        />
      )}
      <label className="flex items-center gap-1.5 text-muted">
        The old one
        <select value={keep} onChange={(e) => setKeep(Number(e.target.value))} className={`${input} text-[12px]`}>
          {KEEP_OLD.map((k, i) => (
            <option key={k.label} value={i}>
              {k.label}
            </option>
          ))}
        </select>
      </label>
      <button onClick={rotate} disabled={!!problem} className={btn}>
        Rotate
      </button>
      <button onClick={() => setOpen(false)} className="text-muted hover:text-fg">
        Cancel
      </button>
      {problem && <span className="text-subtle">{problem}</span>}
      {error && <span className="text-danger">{error}</span>}
    </span>
  );
}

function NewClient({ onMade, onCancel }: { onMade: (m: MadeMachineClient) => Promise<void>; onCancel: () => void }) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [name, setName] = useState("");
  const [rules, setRules] = useState<Rule[]>([]);
  const [preset, setPreset] = useState<string | null>("read-only");
  const [expiry, setExpiry] = useState(1);
  const [key, setKey] = useState("");
  const [how, setHow] = useState<"github" | "key">("github");
  const [repo, setRepo] = useState("");
  const [ref, setRef] = useState("refs/heads/main");
  const [environment, setEnvironment] = useState("");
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
  const parsed = how === "key" && key.trim() ? publicJwk(key) : null;
  const github = how === "github" ? githubIdentity(repo, ref, environment) : null;
  const missing = rulesMissing(rules, preset, catalog?.presets ?? []);
  const problems = [
    ...(missing ? [missing] : []),
    ...(name.trim() ? [] : ["Name the client"]),
    ...(parsed && "problem" in parsed ? [parsed.problem] : []),
    ...(github && "problem" in github ? [github.problem] : []),
  ];
  const create = async () => {
    setBusy(true);
    setError(null);
    try {
      const ms = EXPIRIES[expiry].ms;
      const public_jwk = parsed && "jwk" in parsed ? parsed.jwk : null;
      const oidc = github && "identity" in github ? github.identity : null;
      const made = await toDo(`Add ${name.trim()}`, () => accessApi.createMachineClient({ name: name.trim(), rules, expires_at: ms === null ? null : Date.now() + ms, public_jwk, oidc }));
      await onMade({ ...made, github: !!oidc });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  if (!catalog) return error ? <div className="p-5"><ErrorNote error={error} /></div> : null;
  return (
    <div className="rise space-y-4 border-b border-line p-5">
      <Suspense fallback={null}>
        <Builder catalog={catalog} rules={rules} onChange={(r, p) => (setRules(r), setPreset(p))} start="read-only" />
      </Suspense>
      {/* Enter in a field creates the client, as the button does; the rules builder's fields don't. */}
      <div className="grid gap-4 sm:grid-cols-2" onKeyDown={enterSubmits(!busy && problems.length === 0, () => void create())}>
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">Name</span>
          <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="nightly report, deploy from CI" maxLength={64} className={`${input} w-full`} />
        </label>
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">Expires after</span>
          <select value={expiry} onChange={(e) => setExpiry(Number(e.target.value))} className={`${input} w-full`}>
            {EXPIRIES.map((x, i) => (
              <option key={x.label} value={i}>
                {x.label}
              </option>
            ))}
          </select>
        </label>
      </div>
      <div className="space-y-2">
        <span className="block text-[12px] text-subtle">How it signs in</span>
        <div className="flex gap-1 text-[12px]" role="radiogroup" aria-label="How it signs in">
          {(
            [
              ["github", "GitHub Actions"],
              ["key", "A key or a secret"],
            ] as const
          ).map(([v, label]) => (
            <button key={v} role="radio" aria-checked={how === v} onClick={() => setHow(v)} className={`${btn} ${how === v ? "border-line-2 bg-panel-2 font-medium text-fg" : "text-muted"}`}>
              {label}
            </button>
          ))}
        </div>
      </div>
      {how === "github" ? (
        <div className="grid gap-4 sm:grid-cols-3">
          <label className="block space-y-1.5">
            <span className="block text-[12px] text-subtle">Repository</span>
            <input value={repo} onChange={(e) => setRepo(e.target.value)} placeholder="acme/web" spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
          </label>
          <label className="block space-y-1.5">
            <span className="block text-[12px] text-subtle">Only on ref (empty: any)</span>
            <input value={ref} onChange={(e) => setRef(e.target.value)} disabled={!!environment.trim()} spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
          </label>
          <label className="block space-y-1.5">
            <span className="block text-[12px] text-subtle">Or only in environment</span>
            <input value={environment} onChange={(e) => setEnvironment(e.target.value)} placeholder="production" spellCheck={false} className={`${input} w-full font-mono text-[12px]`} />
          </label>
          <p className="text-[12px] text-muted sm:col-span-3">
            The repository&apos;s jobs sign in with the OIDC token GitHub gives them: nothing is stored in GitHub, and a fork&apos;s or
            another repository&apos;s job can&apos;t.
          </p>
        </div>
      ) : (
        <label className="block space-y-1.5">
          <span className="block text-[12px] text-subtle">
            Public key (optional: an Ed25519 or P-256 PEM, or a JWK). Without one, roll makes a secret and shows it once.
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
          {busy ? <span className="shimmer">Creating…</span> : how === "github" ? "Create for GitHub Actions" : parsed && "jwk" in parsed ? "Create with this key" : "Create with a secret"}
        </button>
        <button onClick={onCancel} className={btn}>
          Cancel
        </button>
        {problems.length > 0 && <span className="text-[12px] text-subtle">{problems[0]}</span>}
      </div>
    </div>
  );
}

function Made({ made }: { made: MadeMachineClient }) {
  const { copied, copy } = useCopy();
  const secret = made.client_secret;
  const curl = made.github
    ? githubStep(made.client_id, made.token_endpoint)
    : secret
    ? `curl -s ${made.token_endpoint} -u "${made.client_id}:$ROLL_CLIENT_SECRET" -d grant_type=client_credentials`
    : `curl -s ${made.token_endpoint} -d grant_type=client_credentials \\\n  -d client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer \\\n  -d client_assertion="$JWT"`;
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
    <div className="rise space-y-3 border-b border-line p-5">
      <p className="text-[13px] font-medium">{made.grant.name} is ready</p>
      <div className="grid gap-3 sm:grid-cols-2">
        {field("Client id", "client-id", made.client_id)}
        {field("Token endpoint", "token-endpoint", made.token_endpoint)}
      </div>
      {secret && field("Client secret: copy it now, it isn't shown again", "client-secret", secret)}
      <p className="text-[12px] text-muted">
        {made.github
          ? "Nothing to store in GitHub. Add this step to the workflow; later steps get ROLL_TOKEN:"
          : secret
          ? "Trade it for a token with client_secret_basic (or client_secret_post):"
          : "Sign a JWT with its private key (iss and sub the client id, aud the token endpoint, a new jti, at most 5 minutes to live), then trade it:"}
      </p>
      <div className="relative">
        <pre className="whitespace-pre-wrap [overflow-wrap:anywhere] rounded-lg border border-line-2 bg-raised py-2 pl-3 pr-10 font-mono text-[12px]">{curl}</pre>
        <span className="absolute right-2 top-2">
          <CopyButton id="trade" text={curl} copied={copied} onCopy={copy} />
        </span>
      </div>
    </div>
  );
}
