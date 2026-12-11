import { Check, Copy, Pencil, Plus, RefreshCw, Send } from "lucide-react";
import { showNotice } from "@/lib/notice";
import { copySecret } from "@/lib/clipboard";
import { useDeferredValue, useEffect, useId, useRef, useState } from "react";
import { FOLDER_PATH, offered, SECRET_KEY, type Action, type NewSync, type Sync, type SyncKind, type SyncPreview } from "@/lib/secrets-api";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, label, primary, Section, Teach, useLoad } from "./ui";

/**
 * What a certificate sync's 401 or 403 means, in a person's words: roll keeps only the platform's
 * status and code (never its message), so the row says whose credential was refused and what it
 * needs (docs/secrets.md, "Getting certificates where TLS terminates").
 */
export function refusedHint(s: Pick<Sync, "kind" | "error" | "target">): string | null {
  if (!s.error || !/\b40[13]\b/.test(s.error)) return null;
  const t = (s.target ?? {}) as Record<string, unknown>;
  const str = (k: string) => (typeof t[k] === "string" ? (t[k] as string) : "");
  if (s.kind === "cloudflare-cert") return `Cloudflare refused the token in ${str("token_key") || "its token key"}: it needs SSL and Certificates: Edit on this zone.`;
  if (s.kind === "aws-acm") return `AWS refused the role ${str("role") || "it signs in as"}: it needs acm:ImportCertificate and acm:AddTagsToCertificate.`;
  if (s.kind === "azure-keyvault-cert") return `Key Vault refused the service principal${str("client_id") ? ` ${str("client_id")}` : ""}: it needs to import certificates in ${str("vault") || "the vault"}.`;
  return null;
}

/** Syncs (docs/secrets.md, "Syncs"): one-way pushes of an environment's values to GitHub, a webhook or a deploy hook. The credentials and keys that used to share this tab are in `panels.tsx`. */
export function SyncsView() {
  const { api } = useSecrets();
  const list = useLoad(() => api.listSyncs(), [api]);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const [made, setMade] = useState<{ id: string; secret: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const syncs = list.data?.syncs ?? [];
  const kinds = list.data?.kinds ?? [];
  // What the caller may do in each sync's folder (its folders answer's `can`), asked once per folder.
  const places = [...new Set(syncs.map((s) => `${s.environment}\n${s.path}`))].sort().join("\t");
  const cans = useLoad(
    () =>
      Promise.all(
        places
          .split("\t")
          .filter(Boolean)
          .map((k) => {
            const [env, path] = k.split("\n");
            return api.folders(env, path).then(
              (f) => [k, f.can] as const,
              () => [k, undefined] as const,
            );
          }),
      ).then((all) => new Map(all)),
    [api, places],
  );
  // A sync just made (or due, or a Run now queued) pushes within seconds: its row follows, read
  // again every 2 s while one is pending, for 30 s at most (a paused or stuck one waits for a reload).
  const pending = syncs.some((s) => s.status === "pending" || s.queued);
  const reads = useRef(0);
  useEffect(() => {
    if (!pending) {
      reads.current = 0;
      return;
    }
    if (reads.current >= 15) return;
    const t = setTimeout(() => {
      reads.current += 1;
      list.reload();
    }, 2000);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [list.data, pending]);

  return (
    <div className="mx-auto max-w-4xl space-y-8 px-4 py-5">
      <Section
        title="Syncs"
        aside={
          kinds.length > 0 && (
            <button className={button} onClick={() => setCreating((c) => !c)}>
              <Plus className="size-3.5" /> New sync
            </button>
          )
        }
      >
        <p className="mb-2 text-[11.5px] text-muted">
          A sync pushes an environment&apos;s values to a platform outside roll whenever they change, one way. Values edited there are overwritten at the key&apos;s next change.
        </p>
        {made && <SigningSecret id={made.id} secret={made.secret} onDone={() => setMade(null)} />}
        {creating && (
          <NewSyncForm
            kinds={kinds}
            onCancel={() => setCreating(false)}
            onCreate={async (s) => {
              setError(null);
              try {
                const r = await api.createSync(s);
                if (r.signing_secret) setMade({ id: r.id, secret: r.signing_secret });
                setCreating(false);
                list.reload();
              } catch (e) {
                setError(errorText(e));
              }
            }}
          />
        )}
        <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-3" />
        {list.data && syncs.length === 0 && !creating ? (
          <Teach title="No syncs yet">
            {kinds.length === 0
              ? "This server has no sync kinds registered, so nothing can be synced from here."
              : `Push an environment's values to ${kinds.map((k) => k.label).join(", ")}, every time they change.`}
          </Teach>
        ) : (
          syncs.length > 0 && (
            <div className={`${card} divide-y divide-line`}>
              {syncs.map((s) =>
                editing === s.id ? (
                  <div key={s.id} className="p-2">
                    <NewSyncForm
                      kinds={kinds}
                      editing={s}
                      onCancel={() => setEditing(null)}
                      onCreate={async (d) => {
                        setError(null);
                        try {
                          await api.editSync(s.id, { target: d.target, keys: d.keys, prefix: d.prefix, template: d.template, keep_removed: d.keep_removed });
                          setEditing(null);
                          showNotice({ text: `Saved the sync to ${targetSummary(s)}. It pushes again now.` });
                          list.reload();
                        } catch (e) {
                          setError(errorText(e));
                        }
                      }}
                    />
                  </div>
                ) : (
                  <SyncRow key={s.id} sync={s} kind={kinds.find((k) => k.kind === s.kind)} can={offered(cans.data?.get(`${s.environment}\n${s.path}`))} onEdit={() => setEditing(s.id)} onChanged={list.reload} onError={setError} />
                ),
              )}
            </div>
          )
        )}
      </Section>
    </div>
  );
}

/** The kind picker's groups, in order; `[]`: every kind no group names. */
const GROUPS: [string, string[]][] = [
  ["CI", ["github", "gitlab", "azure-devops", "circleci", "bitbucket"]],
  ["Hosting", ["vercel", "netlify", "render", "fly", "railway", "heroku", "digitalocean", "cloudflare"]],
  ["Pages and backends", ["cloudflare-pages", "supabase"]],
  ["Clouds and clusters", ["aws-ssm", "aws-secrets-manager", "google-secret-manager", "azure-key-vault", "azure-app-configuration", "vault-kv", "kubernetes", "terraform-cloud"]],
  ["Certificates", ["aws-acm", "azure-keyvault-cert", "cloudflare-cert"]],
  ["Anything else", []],
];

/** What a sync's target is, in a few words: `owner/app · production`, or a URL's host. */
function targetSummary(s: Sync): string {
  const t = s.target;
  const str = (k: string) => (typeof t[k] === "string" ? (t[k] as string) : "");
  if (str("repo")) return str("environment") ? `${str("repo")} · ${str("environment")}` : str("repo");
  if (s.kind === "kubernetes") return `${str("namespace")}/${str("secret")}`;
  if (s.kind === "gitlab") return `${str("project")} · ${str("environment_scope") || "*"}`;
  if (s.kind === "render") return str("service");
  if (s.kind === "supabase") return str("project_ref");
  if (s.kind === "cloudflare-pages") return `${str("project")} · ${str("environment")}`;
  if (s.kind === "azure-app-configuration") return `${str("store")}${str("label") ? ` · ${str("label")}` : ""}${str("prefix") ? ` · ${str("prefix")}…` : ""}`;
  if (s.kind === "vault-kv") return `${str("mount") || "secret"}/${str("path")}`;
  if (s.kind === "netlify") return `${str("site")} · ${str("context") || "all"}`;
  if (s.kind === "fly") return str("app");
  if (s.kind === "railway") return `${str("project")} · ${str("environment")}${str("service") ? ` · ${str("service")}` : ""}`;
  if (s.kind === "heroku") return str("app");
  if (s.kind === "digitalocean") return str("component") ? `${str("app")} · ${str("component")}` : str("app");
  if (s.kind === "circleci") return str("project");
  if (s.kind === "bitbucket") return `${str("workspace")}/${str("repo")}${str("environment") ? " · deployment" : ""}`;
  if (s.kind === "aws-ssm") return `${str("region")} · ${str("prefix")}`;
  if (s.kind === "aws-secrets-manager") return `${str("region")} · ${str("secret_name")}`;
  if (s.kind === "google-secret-manager") return `${str("project")}${str("prefix") ? ` · ${str("prefix")}…` : ""}`;
  if (s.kind === "azure-key-vault") return str("vault");
  if (s.kind === "azure-devops") return `${str("organization")}/${str("project")} · ${str("group")}`;
  if (s.kind === "aws-acm") return `${str("region")} · ${str("role")}`;
  if (s.kind === "azure-keyvault-cert") return `${str("vault")}/${str("certificate")}`;
  if (s.kind === "cloudflare-cert") return `zone ${str("zone")}`;
  if (s.kind === "terraform-cloud") return `${str("workspace_id")} · ${str("category") || "env"}`;
  if (str("url")) {
    try {
      return new URL(str("url")).host;
    } catch {
      return str("url");
    }
  }
  return Object.values(t)
    .filter((v) => typeof v === "string")
    .join(" · ");
}

const STATUS: Record<Sync["status"], { text: string; tone: string }> = {
  ok: { text: "synced", tone: "text-ok" },
  pending: { text: "pending", tone: "text-muted" },
  error: { text: "error", tone: "text-danger" },
};

/** Running, pausing and deleting a sync take what making it did: `admin` in its folder, `reveal` for roll's own targets (a roll search cluster's inference). */
const manages = (kind: string, can: (a: Action) => boolean) => (kind === "search-inference" ? can("reveal") : can("admin"));

function SyncRow({ sync: s, kind, can, onEdit, onChanged, onError }: { sync: Sync; kind?: SyncKind; can: (a: Action) => boolean; onEdit: () => void; onChanged: () => void; onError: (e: string) => void }) {
  const { api } = useSecrets();
  const [running, setRunning] = useState(false);
  const [sure, setSure] = useState(false);
  const [alsoRemove, setAlsoRemove] = useState(false);
  const status = STATUS[s.status] ?? STATUS.pending;
  // A certificate sync's certificate and private key stay at the target unless it's removed too.
  const removable = !!kind?.certificate && !!s.remote_id;
  const run = async () => {
    setRunning(true);
    try {
      await api.runSync(s.id);
    } catch (e) {
      onError(errorText(e));
    } finally {
      setRunning(false);
      onChanged();
    }
  };
  return (
    <div className="px-3 py-2">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <Send className="size-3.5 text-muted" />
        <span className="min-w-0 leading-tight">
          <span className="block truncate text-[12.5px] font-medium">{targetSummary(s)}</span>
          <span className="block text-[10.5px] text-subtle">{kind?.label ?? s.kind}</span>
        </span>
        <span className="font-mono text-[11px] text-subtle">
          {s.environment}
          {s.path === "/" ? "" : `:${s.path}`}
        </span>
        {(s.keys || s.prefix || s.template || s.keep_removed) && (
          <span className="text-[11px] text-subtle">
            {s.keys ? `${s.keys.length} ${s.keys.length === 1 ? "key" : "keys"}` : "all keys"}
            {s.template ? <span className="font-mono"> · {s.template}</span> : s.prefix ? <span className="font-mono"> · {s.prefix}*</span> : null}
            {s.keep_removed ? " · keeps removed" : null}
          </span>
        )}
        <span className="ml-auto flex items-center gap-2 text-right text-[11px] text-subtle">
          {s.paused_at ? <span className="text-muted" title={s.paused_why ?? undefined}>paused {ago(s.paused_at)}</span> : <span className={running ? "shimmer" : status.tone}>{running ? "pushing…" : status.text}</span>}
          {/* The time is the last push that worked: beside "error" it says so, never as when it failed. */}
          <span>{s.last_synced_at ? `${s.status === "error" ? "last synced " : ""}${ago(s.last_synced_at)} · ${s.synced} at the target` : "never synced"}</span>
        </span>
        {!manages(s.kind, can) ? null : s.paused_at ? (
          <button className={ghost} onClick={() => api.setSyncPaused(s.id, false).then(onChanged, (e) => onError(errorText(e)))} title="Push again; what changed while it was paused goes out">
            <RefreshCw className="size-3.5" /> Resume
          </button>
        ) : (
          <button className={ghost} onClick={run} disabled={running} title="Push every key now">
            <RefreshCw className={`size-3.5 ${running ? "animate-spin motion-reduce:animate-none" : ""}`} /> Run now
          </button>
        )}
        {kind && manages(s.kind, can) && !sure && (
          <button className={ghost} onClick={onEdit} aria-label={`Edit the sync to ${targetSummary(s)}`} title="Change its target, keys or names">
            <Pencil className="size-3.5" />
          </button>
        )}
        {!manages(s.kind, can) ? null : sure ? (
          <span className="flex items-center gap-1">
            {removable && (
              <label className="mr-1 flex items-center gap-1.5 text-[11.5px] text-muted" title="Delete the certificate and its private key there first; the sync stays if that fails">
                <input type="checkbox" checked={alsoRemove} onChange={(e) => setAlsoRemove(e.target.checked)} /> also remove it from {kind?.label ?? s.kind}
              </label>
            )}
            <button className={dangerButton} onClick={() => api.deleteSync(s.id, removable && alsoRemove).then(onChanged, (e) => (setSure(false), onError(errorText(e)), onChanged()))}>
              Delete
            </button>
            <button className={ghost} onClick={() => setSure(false)}>
              Keep
            </button>
          </span>
        ) : (
          <button className={ghost} onClick={() => setSure(true)} title={removable ? "Delete the sync; the certificate and its private key stay at the target unless you remove them too" : "Delete the sync; what it pushed stays at the target"}>
            Delete
          </button>
        )}
      </div>
      {s.subject && (
        <p className="mt-0.5 truncate pl-6 font-mono text-[10.5px] text-subtle" title="The subject your cloud's trust names: roll's issuer signs a token for it at each push, and no cloud key is kept">
          trust subject {s.subject}
        </p>
      )}
      {s.remote_id && <p className="mt-0.5 truncate pl-6 font-mono text-[10.5px] text-subtle" title="What the target calls the certificate: each renewal replaces it">{s.remote_id}</p>}
      {s.status === "error" && s.error && <p className="mt-1 pl-6 text-[11.5px] break-words text-danger">{s.error}</p>}
      {s.status === "error" && s.error && refusedHint(s) && <p className="mt-0.5 pl-6 text-[11.5px] text-muted">{refusedHint(s)}</p>}
      <p className="mt-0.5 pl-6 text-[10.5px] text-faint">
        <ActorMark who={s.created_by} /> · created {ago(s.created_at)}
      </p>
    </div>
  );
}

function SigningSecret({ id, secret, onDone }: { id: string; secret: string; onDone: () => void }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="fade-in mb-3 rounded-xl border border-accent/40 bg-panel p-3 shadow-card inset-shadow-highlight" role="status">
      <p className="text-[12.5px]">
        <b className="font-mono font-medium">{id}</b> <span className="text-muted">signs its requests with this secret. Copy it now: it isn&apos;t shown again.</span>
      </p>
      <div className="mt-2 flex items-center gap-2">
        <code className="min-w-0 flex-1 break-all rounded-md border border-line-2 bg-panel-2 px-2 py-1.5 font-mono text-[12px] select-all">{secret}</code>
        <button
          className={button}
          onClick={() => {
            void copySecret(secret).catch(() => {});
            setCopied(true);
            setTimeout(() => setCopied(false), 1200);
          }}
        >
          {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />} Copy
        </button>
        <button className={ghost} onClick={onDone}>
          Done
        </button>
      </div>
      <p className="mt-2 font-mono text-[11px] text-subtle">X-Roll-Signature-256: sha256=HMAC(secret, &quot;&lt;X-Roll-Timestamp&gt;.&lt;body&gt;&quot;)</p>
    </div>
  );
}

/**
 * A new sync, or `editing` one in place (`PUT …/syncs/{id}`): its kind, environment and folder are
 * what it is, so they show but don't change; its target, keys and naming do, checked as a new one.
 */
function NewSyncForm({ kinds, editing, onCreate, onCancel }: { kinds: SyncKind[]; editing?: Sync; onCreate: (s: NewSync) => Promise<void>; onCancel: () => void }) {
  const { standard, previews, api } = useSecrets();
  const errId = useId();
  const envs = [...standard, ...previews];
  const [kindName, setKindName] = useState(editing?.kind ?? kinds[0]?.kind ?? "");
  const [target, setTarget] = useState<Record<string, string>>(() => Object.fromEntries(Object.entries(editing?.target ?? {}).map(([k, v]) => [k, v == null ? "" : String(v)])));
  const [env, setEnv] = useState(editing?.environment ?? standard.find((e) => e.slug === "production")?.slug ?? envs[0]?.slug ?? "");
  const [path, setPath] = useState(editing?.path ?? "/");
  const [keys, setKeys] = useState(editing?.keys?.join(", ") ?? "");
  const [prefix, setPrefix] = useState(editing?.prefix ?? "");
  const [template, setTemplate] = useState(editing?.template ?? "");
  const [keepRemoved, setKeepRemoved] = useState(!!editing?.keep_removed);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<SyncPreview | string | null>(null);
  const kind = kinds.find((k) => k.kind === kindName);
  const keyList = keys.split(/[\s,]+/).filter(Boolean);
  const badKeys = keyList.filter((k) => !SECRET_KEY.test(k));
  const prefixOk = prefix === "" || /^[A-Za-z0-9_]{1,64}$/.test(prefix);
  // `{{key}}` once; the server checks the rest (and the platform's own names).
  const templateOk = template === "" || (template.length <= 128 && template.split("{{key}}").length === 2);
  // A certificate kind pushes one managed pki key: named alone, no prefix.
  const cert = !!kind?.certificate;
  const keysOk = cert ? keyList.length === 1 : true;
  // What the caller may do in the chosen folder (its folders answer's `can`, asked once the folder
  // settles): "Create sync" is offered only where they may make one.
  const place = FOLDER_PATH.test(path) && env ? `${env}\n${path}` : "";
  const settled = useDeferredValue(place);
  const [folderCan, setFolderCan] = useState<{ at: string; can: Action[] | undefined } | null>(null);
  useEffect(() => {
    if (!settled) return;
    let live = true;
    const [e, p] = settled.split("\n");
    api.folders(e, p).then(
      (f) => live && setFolderCan({ at: settled, can: f.can }),
      () => live && setFolderCan({ at: settled, can: undefined }),
    );
    return () => {
      live = false;
    };
  }, [api, settled]);
  const known = !!place && folderCan?.at === place;
  const may = known && manages(kindName, offered(folderCan?.can));
  const ok = may && !!kind && !!env && FOLDER_PATH.test(path) && badKeys.length === 0 && keysOk && (cert || (prefixOk && templateOk)) && kind.fields.every((f) => !f.required || (target[f.name] ?? "").trim() !== "");

  const draft = (): NewSync => {
    const t: Record<string, string> = {};
    for (const f of kind?.fields ?? []) {
      const v = (target[f.name] ?? "").trim();
      if (v) t[f.name] = v;
    }
    return {
      environment: env,
      path,
      kind: kindName,
      target: t,
      ...(keyList.length && { keys: keyList }),
      ...(prefix && !cert && { prefix }),
      ...(template && !cert && { template }),
      ...(keepRemoved && !cert && { keep_removed: true }),
    };
  };
  return (
    <form
      className="rise mb-3 space-y-3 rounded-xl border border-line-2 bg-panel p-3 shadow-card inset-shadow-highlight"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!ok || !kind) return;
        setBusy(true);
        await onCreate(draft());
        setBusy(false);
      }}
      onKeyDown={(e) => e.key === "Escape" && onCancel()}
    >
      <div className="grid gap-3 sm:grid-cols-3">
        <label>
          <span className={label}>Kind</span>
          <select
            value={kindName}
            disabled={!!editing}
            onChange={(e) => {
              setKindName(e.target.value);
              setTarget({});
            }}
            className={field}
          >
            {GROUPS.map(([group, members]) => {
              const these = kinds.filter((k) => (members.length ? members.includes(k.kind) : !GROUPS.some(([, m]) => m.includes(k.kind))));
              return (
                these.length > 0 && (
                  <optgroup key={group} label={group}>
                    {these.map((k) => (
                      <option key={k.kind} value={k.kind}>
                        {k.label}
                      </option>
                    ))}
                  </optgroup>
                )
              );
            })}
          </select>
        </label>
        <label>
          <span className={label}>Environment</span>
          <select value={env} disabled={!!editing} onChange={(e) => setEnv(e.target.value)} className={field}>
            {envs.map((e) => (
              <option key={e.slug} value={e.slug}>
                {e.name} ({e.slug})
              </option>
            ))}
          </select>
        </label>
        <label>
          <span className={label}>Folder</span>
          <input value={path} readOnly={!!editing} onChange={(e) => setPath(e.target.value)} className={`${field} font-mono`} aria-invalid={!FOLDER_PATH.test(path)} aria-describedby={FOLDER_PATH.test(path) ? undefined : `${errId}-path`} />
          {!FOLDER_PATH.test(path) && <span id={`${errId}-path`} className="mt-1 block text-[11.5px] text-danger">A path is / or /folder/…</span>}
        </label>
      </div>
      {kind && kind.fields.length > 0 && (
        <div className="grid gap-3 sm:grid-cols-2">
          {kind.fields.map((f, i) => (
            <label key={f.name}>
              <span className={label}>
                {f.label}
                {!f.required && " (optional)"}
              </span>
              <input autoFocus={i === 0} value={target[f.name] ?? ""} onChange={(e) => setTarget((t) => ({ ...t, [f.name]: e.target.value }))} placeholder={f.placeholder} className={`${field} font-mono`} />
            </label>
          ))}
        </div>
      )}
      {kind && !kind.values && !cert && <p className="text-[11.5px] text-muted">This kind sends no values: only that the environment changed, and which keys.</p>}
      {cert ? (
        <label className="block">
          <span className={label}>Key linked to the certificate</span>
          <input value={keys} onChange={(e) => setKeys(e.target.value)} placeholder="TLS_CERT" className={`${field} font-mono`} aria-invalid={badKeys.length > 0 || (keys !== "" && !keysOk)} aria-describedby={badKeys.length > 0 || keyList.length > 1 ? `${errId}-keys` : undefined} />
          <span className="mt-1 block text-[11.5px] text-muted">One key of this folder linked managed to a project CA. Its certificate, private key and chain go out on issue and on every rotation, replacing the same certificate at the target.</span>
        </label>
      ) : (
        <div className="grid gap-3 sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)]">
          <label>
            <span className={label}>Keys (empty for all)</span>
            <input value={keys} onChange={(e) => setKeys(e.target.value)} placeholder="DATABASE_URL, STRIPE_KEY" className={`${field} font-mono`} aria-invalid={badKeys.length > 0} aria-describedby={badKeys.length > 0 ? `${errId}-keys` : undefined} />
          </label>
          <label>
            <span className={label}>Prefix at the target (optional)</span>
            <input value={prefix} onChange={(e) => setPrefix(e.target.value)} placeholder="APP_" className={`${field} font-mono`} aria-invalid={!prefixOk} aria-describedby={prefixOk ? undefined : `${errId}-prefix`} />
            {!prefixOk && <span id={`${errId}-prefix`} className="mt-1 block text-[11.5px] text-danger">Up to 64 letters, digits and _.</span>}
          </label>
          <label>
            <span className={label}>Name template (optional)</span>
            <input value={template} onChange={(e) => setTemplate(e.target.value)} placeholder="{{ENVIRONMENT}}__{{key}}" className={`${field} font-mono`} aria-invalid={!templateOk} aria-describedby={templateOk ? undefined : `${errId}-template`} />
            {!templateOk && <span id={`${errId}-template`} className="mt-1 block text-[11.5px] text-danger">{"{{key}} once, in at most 128 characters."}</span>}
          </label>
          <label className="flex items-center gap-2 self-end pb-1.5 text-[12.5px]">
            <input type="checkbox" checked={keepRemoved} onChange={(e) => setKeepRemoved(e.target.checked)} />
            Keep keys removed here at the target
          </label>
        </div>
      )}
      {known && !may && (
        <p className="text-[11.5px] text-danger" role="status">
          You can&apos;t make a sync from {env} <span className="font-mono">{path}</span>: it takes {kindName === "search-inference" ? "reveal" : "admin"} in that folder.
        </p>
      )}
      {badKeys.length > 0 && <p id={`${errId}-keys`} className="text-[11.5px] text-danger">Not a key: {badKeys.join(", ")}</p>}
      {cert && badKeys.length === 0 && keyList.length > 1 && <p id={`${errId}-keys`} className="text-[11.5px] text-danger">One key only: a certificate sync pushes one certificate.</p>}
      {preview && (
        <div className="rounded-lg border border-line-2 bg-panel-2 px-3 py-2 text-[12px]" role="status">
          {typeof preview === "string" ? (
            <p className="text-danger">{preview}</p>
          ) : (
            <>
              {cert ? (
                <p className="text-muted">
                  It would push <span className="font-mono text-[11.5px] text-fg">{preview.names.join(", ") || "nothing"}</span>'s certificate, private key and chain
                  {preview.credentials.length > 0 && <> (never its credential {preview.credentials.join(", ")})</>}.
                </p>
              ) : (
                <>
                  <p className="text-muted">
                    It would push {preview.names.length} {preview.names.length === 1 ? "name" : "names"}
                    {preview.credentials.length > 0 && <> (never its credential {preview.credentials.join(", ")})</>}:
                  </p>
                  <p className="mt-1 font-mono text-[11.5px] text-fg">{preview.names.join(", ") || "nothing"}</p>
                </>
              )}
              {preview.missing_credentials.length > 0 && <p className="mt-1 text-danger">Not set here: {preview.missing_credentials.join(", ")}, so the first push would fail.</p>}
              {preview.unknown_keys.length > 0 && <p className="mt-1 text-danger">No such key here: {preview.unknown_keys.join(", ")}.</p>}
            </>
          )}
        </div>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" className={ghost} disabled={!ok} onClick={() => api.previewSync(draft()).then(setPreview, (e) => setPreview(errorText(e)))} title="What it would push (names only), before it exists">
          Preview
        </button>
        <button type="button" className={ghost} onClick={onCancel}>
          Cancel
        </button>
        <button type="submit" className={primary} disabled={!ok || busy}>
          {editing ? (busy ? "Saving…" : "Save sync") : busy ? "Creating…" : "Create sync"}
        </button>
      </div>
    </form>
  );
}
