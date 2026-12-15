import { Cloud, Database, GitBranch, KeyRound, LayoutGrid, Leaf, Link2, RotateCw, ShieldCheck, Ship, Snowflake, Terminal, Users, type LucideIcon } from "lucide-react";
import { useMemo, useState } from "react";
import { Link } from "@/components/link";
import { SECRET_KEY, type Batch, type Environment, type LinkField, type LinkMode, type LinkTarget, type Op } from "@/lib/secrets-api";
import type { ResourceKind } from "@/lib/workspace-api";
import { Dialog } from "../agents/ui/dialog";
import { Segmented } from "../agents/ui/toggle-group";
import { KIND_ICON } from "../workspace/kind";
import { useSecrets } from "./secrets-page";
import { enterSubmits } from "@/components/ui";
import { ErrorNote, field, sized, ghost, primary, useLoad } from "./ui";
import { Connecting } from "@/components/loading";

/** Link kinds that aren't canvas resources: roll secrets' own registries. */
const OWN_KINDS: Record<string, { icon: LucideIcon; label: string }> = {
  rotator: { icon: RotateCw, label: "Rotator" },
  saas: { icon: RotateCw, label: "SaaS rotator" },
  aws: { icon: Cloud, label: "AWS role" },
  aws_iam_user: { icon: KeyRound, label: "IAM user" },
  outside_database: { icon: Database, label: "Database outside roll" },
  directory: { icon: Users, label: "Directory (LDAP)" },
  snowflake: { icon: Snowflake, label: "Snowflake" },
  mongodb_atlas: { icon: Leaf, label: "MongoDB Atlas" },
  pki: { icon: ShieldCheck, label: "Certificate authority" },
  ssh: { icon: Terminal, label: "SSH CA" },
  gcp: { icon: Cloud, label: "GCP account" },
  azure: { icon: Cloud, label: "Azure account" },
  github_app: { icon: GitBranch, label: "GitHub App" },
  kubernetes: { icon: Ship, label: "Kubernetes cluster" },
};

/** A Kubernetes name: namespaces are DNS labels, service accounts DNS subdomains. */
const K8S_LABEL = /^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/;
/** A Kubernetes token's lease is a day at most. */
const K8S_TTL_MAX = 24 * 60;
const RULES_PLACEHOLDER = '[{"apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"]}]';

/** `role_rules` typed as JSON: a list of Kubernetes PolicyRules (the server checks each one), or null. */
function parseRules(text: string): Record<string, unknown>[] | null {
  try {
    const v: unknown = JSON.parse(text);
    const rule = (r: unknown): r is Record<string, unknown> => typeof r === "object" && r !== null && !Array.isArray(r);
    return Array.isArray(v) && v.length > 0 && v.every(rule) ? v : null;
  } catch {
    return null;
  }
}

/** `contents:read, pull_requests:write` as GitHub's permissions map; null when a part isn't `name:level`. */
export function parsePermissions(text: string): Record<string, string> | null {
  const out: Record<string, string> = {};
  for (const part of text.split(",").map((p) => p.trim()).filter(Boolean)) {
    const m = /^([a-z_]{1,64})\s*:\s*(read|write|admin)$/.exec(part);
    if (!m) return null;
    out[m[1]] = m[2];
  }
  return out;
}

/** A link target's kind: a canvas resource's icon, roll secrets' own, or a plain link for one this dashboard doesn't know yet. */
function kindOf(kind: string): { icon: LucideIcon; label: string } {
  return OWN_KINDS[kind] ?? { icon: KIND_ICON[kind as ResourceKind] ?? Link2, label: kind };
}

function LinkKindTile({ kind }: { kind: string }) {
  const Icon = kindOf(kind).icon;
  return (
    <span className="grid size-[22px] shrink-0 place-items-center rounded-md border border-line-2 bg-raised text-fg inset-shadow-highlight">
      <Icon className="size-3.5" />
    </span>
  );
}

const MODE_LABEL: Record<LinkMode, string> = { live: "Live", managed: "Managed", dynamic: "Dynamic" };
const MODE_HELP: Record<LinkMode, string> = {
  live: "Read from the resource whenever it's resolved, so it's always current.",
  managed: "roll issues a credential, stores it as the value, and can rotate it.",
  dynamic: "Every resolve (roll run, an app's start) issues a short-lived credential, revoked when its lease ends.",
};

/** What a queue link's own user may do on its vhost (rolld's `Queue` provider, option `permission`). */
type QueueAccess = "read" | "write" | "configure";
const QUEUE_ACCESS: readonly { value: QueueAccess; label: string; title: string }[] = [
  { value: "read", label: "Read", title: "Consume only" },
  { value: "write", label: "Write", title: "Publish and consume" },
  { value: "configure", label: "Configure", title: "Also declare and delete queues, exchanges and bindings" },
];

type Pick = { on: boolean; key: string; mode: LinkMode };
type WriteFn = (run: () => Promise<{ warnings?: string[]; change?: { seq: number } | null }>, batch: Batch, done: string) => Promise<boolean>;

/**
 * "Link a resource": the project's resources and their fields (`GET …/links`). Fields that come
 * from one issued credential (an access key and its secret) are linked together, one mode for the
 * pair, in one change, so they share one credential.
 */
export function LinkDialog({ open, onClose, env, path, taken, onWrite }: { open: boolean; onClose: () => void; env: Environment; path: string; taken: Set<string>; onWrite: WriteFn }) {
  const [n, setN] = useState(0);
  return (
    <Dialog open={open} onClose={onClose} onExited={() => setN((k) => k + 1)} title={`Link a resource in ${env.name}`} lead="The value comes from a resource on the project's canvas and stays correct when it changes or rotates." className="w-[min(720px,100%)]">
      <Form key={n} env={env} path={path} taken={taken} onWrite={onWrite} onClose={onClose} />
    </Dialog>
  );
}

function Form({ env, path, taken, onWrite, onClose }: { env: Environment; path: string; taken: Set<string>; onWrite: WriteFn; onClose: () => void }) {
  const { api, project } = useSecrets();
  const targets = useLoad(() => api.links(), [api]);
  const [at, setAt] = useState<string | null>(null);
  const target = targets.data?.find((t) => `${t.kind}:${t.ref}` === at) ?? targets.data?.[0] ?? null;
  const [picks, setPicks] = useState<Record<string, Pick>>({});
  const [ttl, setTtl] = useState("60");
  const [certNames, setCertNames] = useState("");
  const [principals, setPrincipals] = useState("");
  const [sfRoles, setSfRoles] = useState("");
  const [cluster, setCluster] = useState("");
  const [rotateDays, setRotateDays] = useState("30");
  const [repos, setRepos] = useState("");
  const [perms, setPerms] = useState("");
  const [namespace, setNamespace] = useState("");
  const [serviceAccount, setServiceAccount] = useState("");
  const [audiences, setAudiences] = useState("");
  const [account, setAccount] = useState<"existing" | "generated">("existing");
  const [ruleText, setRuleText] = useState("");
  const [clusterWide, setClusterWide] = useState(false);
  const [queueAccess, setQueueAccess] = useState<QueueAccess>("configure");
  const [busy, setBusy] = useState(false);

  const pickOf = (t: LinkTarget, f: LinkField): Pick => picks[`${t.kind}:${t.ref}:${f.field}`] ?? { on: false, key: f.suggest, mode: f.modes[0] };
  const setPick = (t: LinkTarget, f: LinkField, p: Partial<Pick>) => setPicks((all) => ({ ...all, [`${t.kind}:${t.ref}:${f.field}`]: { ...pickOf(t, f), ...p } }));

  const chosen = useMemo(
    () =>
      (targets.data ?? []).flatMap((t) =>
        t.fields.map((f) => ({ t, f, p: picks[`${t.kind}:${t.ref}:${f.field}`] })).filter((x): x is { t: LinkTarget; f: LinkField; p: Pick } => !!x.p?.on),
      ),
    [targets.data, picks],
  );
  const badKey = chosen.find((c) => !SECRET_KEY.test(c.p.key));
  const dupKey = chosen.find((c, i) => chosen.findIndex((d) => d.p.key === c.p.key) !== i);
  const ttlMinutes = Number(ttl);
  const needsTtl = chosen.some((c) => c.p.mode === "dynamic");
  // GitHub ends an installation token after an hour: its lease can't be longer.
  const needsGitHub = chosen.some((c) => c.t.kind === "github_app");
  const ttlOk = !needsTtl || (Number.isInteger(ttlMinutes) && ttlMinutes >= 1 && ttlMinutes <= (needsGitHub ? 60 : 7 * 24 * 60));
  const repositories = repos.split(",").map((r) => r.trim()).filter(Boolean);
  const permissions = parsePermissions(perms);
  const githubOk = !needsGitHub || (permissions !== null && repositories.every((r) => /^[A-Za-z0-9._-]{1,100}$/.test(r)));
  // A certificate names what it's for (the CA's policy decides which names it signs).
  const needsNames = chosen.some((c) => c.t.kind === "pki");
  const names = certNames.split(",").map((n) => n.trim()).filter(Boolean);
  const namesOk = !needsNames || names.length > 0;
  // An SSH certificate names the server logins it's for (the CA's policy decides which).
  const needsPrincipals = chosen.some((c) => c.t.kind === "ssh");
  const logins = principals.split(",").map((n) => n.trim()).filter(Boolean);
  const principalsOk = !needsPrincipals || logins.length > 0;
  // A Snowflake or Atlas user per lease gets the roles named here (default: all the account gives).
  const needsRoles = chosen.some((c) => (c.t.kind === "snowflake" || c.t.kind === "mongodb_atlas") && c.p.mode === "dynamic");
  const roles = sfRoles.split(",").map((n) => n.trim()).filter(Boolean);
  // An Atlas link may name a cluster: its connection string, and a dynamic user only there.
  const atlas = chosen.some((c) => c.t.kind === "mongodb_atlas");
  const clusterName = cluster.trim();
  const needsCluster = chosen.some((c) => c.t.kind === "mongodb_atlas" && c.f.field === "connection_string");
  const clusterOk = !atlas || (clusterName === "" ? !needsCluster : /^[A-Za-z0-9][A-Za-z0-9-]{0,63}$/.test(clusterName));
  // A managed certificate rotates on a schedule, before it ends (it lives twice that). A SaaS
  // vendor's key may too (empty: on demand only), and must where the vendor ends it by itself
  // (GitLab, Databricks, Entra): the server says how soon.
  const certRotation = chosen.some((c) => c.t.kind === "pki" && c.p.mode === "managed");
  const saasRotation = chosen.some((c) => c.t.kind === "saas");
  const needsRotation = certRotation || saasRotation;
  const rotate = Number(rotateDays);
  const rotateSet = rotateDays.trim() !== "";
  const rotateOk = !needsRotation || (!certRotation && !rotateSet) || (Number.isInteger(rotate) && rotate >= 1 && rotate <= (certRotation ? 198 : 3650));
  // A Kubernetes token is a service account's, in a namespace, for audiences (the API server's own by default):
  // an existing account, or one made per lease with a role of the rules given.
  const needsAccount = chosen.some((c) => c.t.kind === "kubernetes");
  const auds = audiences.split(",").map((a) => a.trim()).filter(Boolean);
  const rules = account === "generated" ? parseRules(ruleText) : null;
  const saOk = account === "generated" ? rules !== null : serviceAccount.length <= 253 && serviceAccount.split(".").every((p) => K8S_LABEL.test(p));
  const accountOk = !needsAccount || (K8S_LABEL.test(namespace) && saOk && auds.length <= 10);
  const k8sAccount = account === "generated" ? { role_rules: rules, ...(clusterWide && { cluster_wide: true }) } : { service_account: serviceAccount };
  const k8sTtlOk = !needsAccount || ttlMinutes <= K8S_TTL_MAX;
  // A queue's issued user gets only the access asked for.
  const queueUser = (c: { t: LinkTarget; p: Pick }) => c.t.kind === "queue" && c.p.mode !== "live";
  const needsQueueAccess = chosen.some(queueUser);

  const submit = async () => {
    const ops: Op[] = chosen.map((c) => ({
      op: "set",
      key: c.p.key,
      link: {
        kind: c.t.kind,
        ref: c.t.ref,
        field: c.f.field,
        mode: c.p.mode,
        ...((c.p.mode === "dynamic" || c.t.kind === "pki" || c.t.kind === "ssh" || (c.t.kind === "saas" && rotateSet) || (c.t.kind === "mongodb_atlas" && clusterName !== "") || queueUser(c)) && {
          options: {
            ...(c.p.mode === "dynamic" && { ttl_minutes: ttlMinutes }),
            ...(c.t.kind === "pki" && { names, ...(c.p.mode === "managed" && { rotate_days: rotate }) }),
            ...(c.t.kind === "saas" && rotateSet && { rotate_days: rotate }),
            ...(c.t.kind === "ssh" && { principals: logins }),
            ...(queueUser(c) && { permission: queueAccess }),
            ...((c.t.kind === "snowflake" || c.t.kind === "mongodb_atlas") && c.p.mode === "dynamic" && roles.length > 0 && { roles }),
            ...(c.t.kind === "mongodb_atlas" && clusterName !== "" && { cluster: clusterName }),
            ...(c.t.kind === "kubernetes" && { namespace, ...k8sAccount, ...(auds.length > 0 && { audiences: auds }) }),
            ...(c.t.kind === "github_app" && {
              ...(repositories.length > 0 && { repositories }),
              ...(permissions && Object.keys(permissions).length > 0 && { permissions }),
            }),
          },
        }),
      },
    }));
    const batch: Batch = { path, ops, message: `linked ${ops.map((o) => o.key).join(", ")}` };
    setBusy(true);
    // The view behind shows the outcome: the change, its error, or the offer to open a change request.
    await onWrite(() => api.batch(env.slug, batch), batch, `Linked ${ops.length} ${ops.length === 1 ? "key" : "keys"}`);
    setBusy(false);
    onClose();
  };

  if (targets.error) return <ErrorNote error={targets.error} />;
  if (!targets.data) return <div className="py-3"><Connecting shape="lines" rows={3} label="Loading the project's resources…" /></div>;
  if (!targets.data.length)
    return (
      <div className="py-6 text-center text-[12.5px] text-muted">
        <p>{project.name} has no linkable resources yet. Add a database, a bucket, a stream or a queue to its canvas, then link its credentials here.</p>
        <Link href={`/dashboard/projects/${project.id}`} className="mt-3 inline-flex items-center gap-1.5 text-accent hover:underline">
          <LayoutGrid className="size-3.5" /> Open {project.name}&apos;s canvas
        </Link>
      </div>
    );

  // Fields of one credential sit together; the rest one by one.
  const groups = target ? groupFields(target.fields) : [];

  const canLink = !(!chosen.length || !!badKey || !!dupKey || !ttlOk || !namesOk || !rotateOk || !principalsOk || !clusterOk || !githubOk || !accountOk || !k8sTtlOk || busy);
  return (
    // Enter in a field links, as the button does once it's enabled.
    <div className="grid gap-3 sm:grid-cols-[200px_minmax(0,1fr)]" onKeyDown={enterSubmits(canLink, () => void submit())}>
      <div className="flex flex-col gap-0.5 sm:max-h-[420px] sm:overflow-y-auto">
        {targets.data.map((t) => {
          const id = `${t.kind}:${t.ref}`;
          const n = t.fields.filter((f) => pickOf(t, f).on).length;
          return (
            <button
              key={id}
              onClick={() => setAt(id)}
              className={`flex items-center gap-2 rounded-lg px-2 py-1.5 text-left transition-colors ${target === t ? "bg-fg/[0.07]" : "hover:bg-fg/[0.04]"}`}
            >
              <LinkKindTile kind={t.kind} />
              <span className="min-w-0 flex-1 leading-tight">
                <span title={t.name} className="block truncate text-[12.5px] font-medium">{t.name}</span>
                <span className="block truncate text-[10.5px] text-subtle">{kindOf(t.kind).label}</span>
              </span>
              {n > 0 && <span className="font-mono text-[10.5px] text-accent">{n}</span>}
            </button>
          );
        })}
      </div>

      {target && (
        <div className="min-w-0 space-y-2 sm:max-h-[420px] sm:overflow-y-auto">
          {groups.map((g) =>
            g.credential ? (
              <CredentialGroup
                key={g.credential}
                name={g.credential}
                fields={g.fields}
                pick={(f) => pickOf(target, f)}
                set={(f, p) => setPick(target, f, p)}
                taken={taken}
              />
            ) : (
              <FieldRow key={g.fields[0].field} f={g.fields[0]} p={pickOf(target, g.fields[0])} set={(p) => setPick(target, g.fields[0], p)} taken={taken} />
            ),
          )}
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 border-t border-line pt-3 sm:col-span-2">
        {needsNames && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Names
            <input value={certNames} onChange={(e) => setCertNames(e.target.value)} placeholder="api.svc.internal" spellCheck={false} className={`${sized} h-7 w-56 font-mono`} aria-label="Certificate names" />
          </label>
        )}
        {needsPrincipals && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Logins
            <input value={principals} onChange={(e) => setPrincipals(e.target.value)} placeholder="deploy" spellCheck={false} className={`${sized} h-7 w-40 font-mono`} aria-label="SSH principals" />
          </label>
        )}
        {needsRoles && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Roles
            <input value={sfRoles} onChange={(e) => setSfRoles(e.target.value)} placeholder={atlas ? "readWrite@shop" : "all the account's"} spellCheck={false} className={`${sized} h-7 w-44 font-mono`} aria-label="Roles" />
          </label>
        )}
        {atlas && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Cluster
            <input value={cluster} onChange={(e) => setCluster(e.target.value)} placeholder="Cluster0" spellCheck={false} className={`${sized} h-7 w-32 font-mono`} aria-label="Atlas cluster" />
          </label>
        )}
        {needsGitHub && (
          <>
            <label className="flex items-center gap-1.5 text-[12px] text-muted">
              Repositories
              <input value={repos} onChange={(e) => setRepos(e.target.value)} placeholder="all the installation's" spellCheck={false} className={`${sized} h-7 w-44 font-mono`} aria-label="GitHub repositories" />
            </label>
            <label className="flex items-center gap-1.5 text-[12px] text-muted">
              Permissions
              <input value={perms} onChange={(e) => setPerms(e.target.value)} placeholder="contents:read" spellCheck={false} className={`${sized} h-7 w-52 font-mono`} aria-label="GitHub permissions" />
            </label>
          </>
        )}
        {needsAccount && (
          <>
            <label className="flex items-center gap-1.5 text-[12px] text-muted">
              Namespace
              <input value={namespace} onChange={(e) => setNamespace(e.target.value)} placeholder="ci" spellCheck={false} className={`${sized} h-7 w-28 font-mono`} aria-label="Namespace" />
            </label>
            <Segmented
              label="Service account"
              value={account}
              onChange={setAccount}
              options={[
                { value: "existing", label: <span className="px-1 text-[11px]">Existing account</span>, title: "A token of a service account the cluster has" },
                { value: "generated", label: <span className="px-1 text-[11px]">Generated role</span>, title: "Per lease: a service account, a role of these rules and its binding, deleted when the lease ends" },
              ]}
            />
            {account === "existing" && (
              <label className="flex items-center gap-1.5 text-[12px] text-muted">
                Service account
                <input value={serviceAccount} onChange={(e) => setServiceAccount(e.target.value)} placeholder="deployer" spellCheck={false} className={`${sized} h-7 w-32 font-mono`} aria-label="Service account" />
              </label>
            )}
            <label className="flex items-center gap-1.5 text-[12px] text-muted">
              Audiences
              <input value={audiences} onChange={(e) => setAudiences(e.target.value)} placeholder="default" title="Comma-separated audiences; none: the API server's own" spellCheck={false} className={`${sized} h-7 w-36 font-mono`} aria-label="Token audiences" />
            </label>
            {account === "generated" && (
              <div className="flex w-full flex-col gap-1.5">
                <textarea
                  value={ruleText}
                  onChange={(e) => setRuleText(e.target.value)}
                  rows={4}
                  placeholder={RULES_PLACEHOLDER}
                  spellCheck={false}
                  className={`${field} h-auto py-1.5 font-mono text-[11.5px]`}
                  aria-label="Role rules (JSON)"
                />
                <label className="flex items-center gap-1.5 text-[12px] text-muted">
                  <input type="checkbox" checked={clusterWide} onChange={(e) => setClusterWide(e.target.checked)} className="accent-[var(--accent)]" />
                  Cluster-wide (a ClusterRole and ClusterRoleBinding)
                </label>
              </div>
            )}
          </>
        )}
        {needsQueueAccess && (
          <span className="flex items-center gap-1.5 text-[12px] text-muted">
            Access
            <Segmented label="Queue access" value={queueAccess} onChange={setQueueAccess} options={QUEUE_ACCESS.map((a) => ({ value: a.value, label: <span className="px-1 text-[11px]">{a.label}</span>, title: a.title }))} />
          </span>
        )}
        {needsRotation && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Rotate every
            <input value={rotateDays} onChange={(e) => setRotateDays(e.target.value)} inputMode="numeric" className={`${sized} h-7 w-14 font-mono`} aria-label="Rotate every (days)" />
            days
          </label>
        )}
        {needsTtl && (
          <label className="flex items-center gap-1.5 text-[12px] text-muted">
            Lease
            <input value={ttl} onChange={(e) => setTtl(e.target.value)} inputMode="numeric" className={`${sized} h-7 w-16 font-mono`} aria-label="Lease minutes" />
            minutes
          </label>
        )}
        <span className="text-[11.5px] text-danger">
          {badKey ? `${badKey.p.key || "A key"} isn't a valid key` : dupKey ? `${dupKey.p.key} is picked twice` : !ttlOk ? (needsGitHub ? "A GitHub token's lease is 1 to 60 minutes" : "A lease is 1 minute to 7 days") : !githubOk ? "Repositories are names in the installation's owner; permissions are name:read, name:write or name:admin" : !namesOk ? "A certificate names what it's for" : !rotateOk ? (certRotation ? "Rotate every 1 to 198 days" : "Rotate every 1 to 3650 days, or leave it empty to rotate on demand") : !principalsOk ? "An SSH certificate names its logins" : !clusterOk ? "A connection string needs its Atlas cluster's name" : !accountOk ? (account === "generated" ? "A generated role names its namespace and its rules, a JSON list" : "A Kubernetes token names its namespace and service account") : !k8sTtlOk ? "A Kubernetes token's lease is a day at most" : ""}
        </span>
        <span className="ml-auto" />
        <button className={ghost} onClick={onClose}>
          Cancel
        </button>
        <button className={primary} disabled={!canLink} onClick={submit}>
          {busy ? "Linking…" : `Link ${chosen.length || ""}`.trim()}
        </button>
      </div>
    </div>
  );
}

function groupFields(fields: LinkField[]): { credential?: string; fields: LinkField[] }[] {
  const out: { credential?: string; fields: LinkField[] }[] = [];
  for (const f of fields) {
    const g = f.credential ? out.find((x) => x.credential === f.credential) : undefined;
    if (g) g.fields.push(f);
    else out.push(f.credential ? { credential: f.credential, fields: [f] } : { fields: [f] });
  }
  return out;
}

function ModePicker({ modes, value, onChange }: { modes: LinkMode[]; value: LinkMode; onChange: (m: LinkMode) => void }) {
  if (modes.length === 1)
    return (
      <span className="text-[11px] text-subtle" title={MODE_HELP[modes[0]]}>
        {MODE_LABEL[modes[0]]}
      </span>
    );
  return <Segmented label="Mode" value={value} onChange={onChange} options={modes.map((m) => ({ value: m, label: <span className="px-1 text-[11px]">{MODE_LABEL[m]}</span>, title: MODE_HELP[m] }))} />;
}

function KeyInput({ p, set, taken }: { p: Pick; set: (p: Partial<Pick>) => void; taken: Set<string> }) {
  return (
    <span className="flex min-w-0 flex-1 flex-col">
      <input value={p.key} onChange={(e) => set({ key: e.target.value, on: true })} spellCheck={false} aria-label="Key" className={`${field} h-7 font-mono text-[12px]`} />
      {p.on && taken.has(p.key) && <span className="mt-0.5 text-[10.5px] text-muted">{p.key} exists: it becomes linked</span>}
    </span>
  );
}

function FieldRow({ f, p, set, taken }: { f: LinkField; p: Pick; set: (p: Partial<Pick>) => void; taken: Set<string> }) {
  return (
    <div className={`flex flex-wrap items-center gap-2 rounded-lg border px-2 py-1.5 transition-colors ${p.on ? "border-line-3 bg-panel" : "border-line-2"}`}>
      <label className="flex w-40 min-w-0 items-center gap-2 text-[12px]">
        <input type="checkbox" checked={p.on} onChange={(e) => set({ on: e.target.checked })} className="accent-[var(--accent)]" />
        <span className="min-w-0 leading-tight">
          <span title={f.label} className="block truncate">{f.label}</span>
          <span className="block truncate font-mono text-[10.5px] text-subtle">
            {f.field}
            {f.secret && " · secret"}
          </span>
        </span>
      </label>
      <KeyInput p={p} set={set} taken={taken} />
      <ModePicker modes={f.modes} value={p.mode} onChange={(mode) => set({ mode })} />
    </div>
  );
}

/** One issued credential's fields: linked together, with one mode. */
function CredentialGroup({ name, fields, pick, set, taken }: { name: string; fields: LinkField[]; pick: (f: LinkField) => Pick; set: (f: LinkField, p: Partial<Pick>) => void; taken: Set<string> }) {
  const all = fields.every((f) => pick(f).on);
  const mode = pick(fields[0]).mode;
  const modes = fields[0].modes.filter((m) => fields.every((f) => f.modes.includes(m)));
  return (
    <div className={`rounded-lg border p-2 transition-colors ${fields.some((f) => pick(f).on) ? "border-line-3 bg-panel" : "border-line-2"}`}>
      <div className="mb-1.5 flex flex-wrap items-center gap-2">
        <KeyRound className="size-3.5 text-muted" />
        <span className="text-[12px] font-medium">One credential</span>
        <span className="font-mono text-[10.5px] text-subtle">{name}</span>
        <span className="ml-auto" />
        <ModePicker modes={modes} value={mode} onChange={(m) => fields.forEach((f) => set(f, { mode: m }))} />
        <button onClick={() => fields.forEach((f) => set(f, { on: !all }))} className={`${ghost} h-6`}>
          {all ? "Unlink all" : `Link all ${fields.length}`}
        </button>
      </div>
      <p className="mb-1.5 text-[11px] text-subtle">Linked together, these share one issued credential, and rotating one rotates all.</p>
      <div className="space-y-1">
        {fields.map((f) => {
          const p = pick(f);
          return (
            <div key={f.field} className="flex items-center gap-2">
              <label className="flex w-40 min-w-0 items-center gap-2 text-[12px]">
                <input type="checkbox" checked={p.on} onChange={(e) => set(f, { on: e.target.checked, mode })} className="accent-[var(--accent)]" />
                <span title={f.label} className="min-w-0 truncate">{f.label}</span>
              </label>
              <KeyInput p={p} set={(x) => set(f, { ...x, mode })} taken={taken} />
            </div>
          );
        })}
      </div>
    </div>
  );
}
