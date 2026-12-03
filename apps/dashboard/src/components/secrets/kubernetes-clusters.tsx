import { Pencil, Plus, Ship, Trash2 } from "lucide-react";
import { useState } from "react";
import type { KubernetesCluster } from "@/lib/secrets-api";
import { useSecrets } from "./secrets-page";
import { ActorMark, ago, button, card, dangerButton, ErrorNote, errorText, field, ghost, primary, Section, useLoad } from "./ui";

/**
 * Kubernetes clusters (docs/secrets.md, "Kubernetes service-account tokens"): roll issues a
 * short-lived token per lease, through the TokenRequest API, of an existing service account (it
 * can't be revoked: it lives until it expires) or of one made for the lease with a role of the
 * link's rules (deleted when the lease ends). The admin token and the cluster's CA are sealed.
 * Each cluster says which namespaces its links may name and whether their roles may be
 * cluster-wide; only a project admin sets that, so a folder admin's link stays inside it.
 */

/** A namespace links may name: a name, a prefix and `*` (`team-*`), or `*`. */
const NAMESPACE = /^(\*|[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?|[a-z0-9][-a-z0-9]{0,61}\*)$/;
/** The namespaces typed in one field, split on commas and spaces. */
const parseNamespaces = (text: string) => text.split(/[\s,]+/).filter(Boolean);
const namespacesOk = (list: string[]) => list.length > 0 && list.length <= 64 && list.every((n) => NAMESPACE.test(n));
/** Why a typed list can't be saved (null: it can, or nothing is typed yet), so a disabled Save says why. */
function namespacesProblem(text: string): string | null {
  const list = parseNamespaces(text);
  const bad = list.filter((n) => !NAMESPACE.test(n));
  if (bad.length) return `Not a namespace: ${bad.join(", ")} (lowercase letters, digits and -, up to 63; a trailing * for a prefix)`;
  if (list.length > 64) return `At most 64 namespaces (${list.length} typed)`;
  return null;
}
/** The problem under a namespaces field, read aloud with it. */
const Problem = ({ id, text }: { id: string; text: string | null }) =>
  text ? (
    <span id={id} role="status" className="mt-1 block text-[11px] text-danger">
      {text}
    </span>
  ) : null;
export function KubernetesClusters() {
  const { api } = useSecrets();
  const list = useLoad(() => api.kubernetesClusters(), [api]);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [token, setToken] = useState("");
  const [ca, setCa] = useState("");
  const [namespaces, setNamespaces] = useState("");
  const [wide, setWide] = useState(false);
  const [editing, setEditing] = useState<{ id: string; namespaces: string; wide: boolean } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const ok = /^[A-Za-z0-9_-]{1,64}$/.test(name) && /^https:\/\/[^\s/@?#]+(\/\S*)?$/.test(url.trim()) && /^\S+$/.test(token.trim()) && namespacesOk(parseNamespaces(namespaces));

  const add = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.addKubernetesCluster({ name, api_url: url.trim(), token: token.trim(), ca_pem: ca.trim() || undefined, namespaces: parseNamespaces(namespaces), cluster_wide: wide });
      setAdding(false);
      setName("");
      setUrl("");
      setToken("");
      setCa("");
      setNamespaces("");
      setWide(false);
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const save = async () => {
    if (!editing) return;
    setBusy(true);
    setError(null);
    try {
      await api.updateKubernetesCluster(editing.id, { namespaces: parseNamespaces(editing.namespaces), cluster_wide: editing.wide });
      setEditing(null);
      list.reload();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const del = (k: KubernetesCluster) =>
    api.deleteKubernetesCluster(k.id).then(
      () => (setDeleting(null), list.reload()),
      (e) => (setDeleting(null), setError(errorText(e))),
    );

  return (
    <Section
      title="Kubernetes clusters"
      aside={
        <button className={button} onClick={() => setAdding((a) => !a)}>
          <Plus className="size-3.5" /> Add a cluster
        </button>
      }
    >
      <p className="mb-2 text-[11.5px] text-muted">
        Short-lived service account tokens, one per lease. Link <span className="font-mono">KUBE_TOKEN</span> to a cluster (dynamic) with the namespace and an existing service account, or rules for a role made per lease, and{" "}
        <span className="font-mono">KUBE_API_URL</span> and <span className="font-mono">KUBE_CA</span> to build a kubeconfig. An existing account&apos;s token works until it expires, so keep leases short; a generated role&apos;s account is deleted when its lease ends.
      </p>
      <ErrorNote error={error ?? list.error} onDismiss={error ? () => setError(null) : undefined} className="mb-2" />
      {adding && (
        <form
          className="rise mb-3 grid gap-2 rounded-xl border border-line-2 bg-panel p-3 sm:grid-cols-[11rem_1fr]"
          onKeyDown={(e) => e.key === "Escape" && !busy && setAdding(false)}
          onSubmit={(e) => {
            e.preventDefault();
            if (ok && !busy) void add();
          }}
        >
          <label>
            <span className="mb-1 block text-[11px] font-medium text-subtle">Name</span>
            <input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="prod-eu" spellCheck={false} className={`${field} font-mono text-[12px]`} />
          </label>
          <label>
            <span className="mb-1 block text-[11px] font-medium text-subtle">API server (https, a public address)</span>
            <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://ABC123.gr7.eu-west-1.eks.amazonaws.com" spellCheck={false} autoComplete="off" className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="sm:col-start-2">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Admin token (kept sealed; a service account that may create tokens)</span>
            <input type="password" value={token} onChange={(e) => setToken(e.target.value)} placeholder="a service account token" spellCheck={false} autoComplete="off" className={`${field} font-mono text-[12px]`} />
          </label>
          <label className="sm:col-start-2">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Namespaces links may name (team-* for a prefix, * for any)</span>
            <input value={namespaces} onChange={(e) => setNamespaces(e.target.value)} placeholder="ci, staging, team-*" spellCheck={false} autoComplete="off" aria-invalid={!!namespacesProblem(namespaces) || undefined} aria-describedby="k8s-namespaces-problem" className={`${field} font-mono text-[12px]`} />
            <Problem id="k8s-namespaces-problem" text={namespacesProblem(namespaces)} />
          </label>
          <label className="sm:col-start-2 flex items-center gap-2 text-[12px] text-muted">
            <input type="checkbox" checked={wide} onChange={(e) => setWide(e.target.checked)} className="accent-[var(--accent)]" /> Links&apos; roles may be cluster-wide
          </label>
          <details className="sm:col-start-2">
            <summary className="cursor-pointer text-[11px] text-subtle select-none">Cluster CA certificate (when the API server&apos;s isn&apos;t publicly trusted)</summary>
            <textarea value={ca} onChange={(e) => setCa(e.target.value)} rows={4} placeholder="-----BEGIN CERTIFICATE-----" spellCheck={false} className={`${field} mt-1 font-mono text-[11px]`} />
          </details>
          <div className="sm:col-start-2 flex gap-2">
            <button type="submit" className={primary} disabled={!ok || busy}>
              {busy ? "Connecting…" : "Add cluster"}
            </button>
            <button type="button" className={ghost} onClick={() => setAdding(false)}>
              Cancel
            </button>
          </div>
        </form>
      )}
      {list.data && list.data.length === 0 && !adding ? (
        <p className="rounded-xl border border-dashed border-line-2 px-3 py-4 text-[12px] text-muted">No Kubernetes clusters. Add one to hand out service account tokens that expire on their own.</p>
      ) : (
        list.data && (
          <div className={`${card} divide-y divide-line`}>
            {list.data.map((k) => (
              <div key={k.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <Ship className="size-3.5 text-muted" />
                <span className="font-mono text-[12px]">{k.name}</span>
                <span title={k.api_url} className="min-w-0 truncate font-mono text-[11.5px] text-subtle">{k.api_url}</span>
                {k.has_ca && <span className="text-[11px] text-muted">its own CA</span>}
                {k.namespaces ? (
                  <span className="font-mono text-[11px] text-muted" title="The namespaces its links may name">
                    {k.namespaces.join(", ")}
                    {k.cluster_wide && <span className="font-sans"> · cluster-wide roles</span>}
                  </span>
                ) : (
                  <span className="text-[11px] text-muted" title="Registered before namespace allowlists: a link to it may name any namespace and make cluster-wide roles">
                    any namespace: set the ones it allows
                  </span>
                )}
                <span className="ml-auto text-[11px] text-subtle">
                  added {ago(k.created_at)} · <ActorMark who={k.created_by} />
                </span>
                {deleting === k.id ? (
                  <span className="flex gap-1">
                    <button className={dangerButton} onClick={() => del(k)}>
                      Delete
                    </button>
                    <button className={ghost} onClick={() => setDeleting(null)}>
                      Keep
                    </button>
                  </span>
                ) : (
                  <span className="flex gap-1">
                    <button className={ghost} onClick={() => setEditing({ id: k.id, namespaces: (k.namespaces ?? []).join(", "), wide: k.namespaces ? k.cluster_wide : false })} aria-label={`Change where the cluster ${k.name}'s links may reach`}>
                      <Pencil className="size-3.5" />
                    </button>
                    <button className={ghost} onClick={() => setDeleting(k.id)} aria-label={`Delete the cluster ${k.name}`}>
                      <Trash2 className="size-3.5" />
                    </button>
                  </span>
                )}
                {editing?.id === k.id && (
                  <form
                    className="rise flex w-full flex-wrap items-center gap-2 pt-1"
                    onKeyDown={(e) => e.key === "Escape" && !busy && setEditing(null)}
                    onSubmit={(e) => {
                      e.preventDefault();
                      if (namespacesOk(parseNamespaces(editing.namespaces)) && !busy) void save();
                    }}
                  >
                    <input autoFocus value={editing.namespaces} aria-invalid={!!namespacesProblem(editing.namespaces) || undefined} aria-describedby="k8s-edit-problem" onChange={(e) => setEditing({ ...editing, namespaces: e.target.value })} placeholder="ci, staging, team-*" aria-label="Namespaces links may name" spellCheck={false} autoComplete="off" className={`${field} min-w-0 flex-1 font-mono text-[12px]`} />
                    <label className="flex items-center gap-2 text-[12px] text-muted">
                      <input type="checkbox" checked={editing.wide} onChange={(e) => setEditing({ ...editing, wide: e.target.checked })} className="accent-[var(--accent)]" /> Cluster-wide roles
                    </label>
                    <button type="submit" className={primary} disabled={!namespacesOk(parseNamespaces(editing.namespaces)) || busy}>
                      Save
                    </button>
                    <button type="button" className={ghost} onClick={() => setEditing(null)}>
                      Cancel
                    </button>
                    <span className="basis-full">
                      <Problem id="k8s-edit-problem" text={namespacesProblem(editing.namespaces)} />
                    </span>
                  </form>
                )}
              </div>
            ))}
          </div>
        )
      )}
    </Section>
  );
}
