import { HorizonMark } from "@roll/brand";
import { ChevronRight, GitBranch, Moon, Plus, RotateCcw } from "lucide-react";
import { Link } from "@/components/link";
import { useEffect, useState } from "react";
import { formatBytes, formatUsd } from "@/lib/roll-api";
import {
  formatCount,
  formatDuration,
  NAME_HINT,
  NAME_RE,
  searchApi,
  type DeletedSearchCluster,
  type SearchCluster,
  type SearchInfo,
  type SearchSettings,
  type SearchUsageAll,
} from "@/lib/search-api";
import { stoppedDelete } from "@/lib/search-clusters";
import { AppShell } from "../app-shell";
import { ago, btn, Connecting, EmptyPanel, ErrorNote, input, Offline, panel, primary, Stats } from "../ui";
import { CredentialsOnce, keptNote, SearchStateDot, SettingsFields, stateLabel, useAction, useSearchClusters } from "./shared";

export function SearchClusters() {
  const { info, clusters, deleted, offline, refresh } = useSearchClusters();
  const { busy, error, run } = useAction(refresh);
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<SearchCluster | null>(null);

  return (
    <AppShell
      crumb="Search"
      actions={
        <button onClick={() => setCreating((c) => !c)} disabled={offline || !info} className={primary}>
          <Plus className="size-3.5" /> New cluster
        </button>
      }
    >
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h1 className="text-2xl font-semibold tracking-[-0.04em]">Search</h1>
          <p className="mt-1 text-[13px] text-muted">
            Elasticsearch-compatible clusters that sleep when idle, wake in milliseconds and branch instantly.
          </p>
        </div>
        {info && (
          <p className="font-mono text-[11px] text-subtle">
            elasticsearch {info.version} · opensearch {info.opensearch_version} · {info.region}
            {info.storage && ` · ${info.storage}`}
          </p>
        )}
      </div>

      <ErrorNote error={error} />

      {created && (
        <CredentialsOnce
          cluster={created}
          title={`${created.name} is ready — save its password`}
          onDone={() => setCreated(null)}
        />
      )}

      {creating && info && (
        <CreateCluster
          info={info}
          busy={busy === "create"}
          onCancel={() => setCreating(false)}
          onCreate={async (name, settings, backups) => {
            const c = await run("create", () => searchApi.create(name, backups ? settings : { ...settings, backups: false }));
            if (c) {
              setCreating(false);
              setCreated(c);
            }
          }}
        />
      )}

      {offline && clusters === null ? (
        <Offline />
      ) : clusters === null || info === null ? (
        <Connecting shape="list" />
      ) : clusters.length === 0 ? (
        !creating && (
          <EmptyPanel>
            <h2 className="text-[15px] font-medium">No search clusters yet</h2>
            <p className="max-w-md text-[13px] text-muted">
              Each cluster speaks the Elasticsearch REST API, so the official clients, searchkick, Laravel Scout and
              Spring Data work unchanged. It loads on the first request and sleeps when idle; its indices stay in object
              storage, so an unused cluster costs only storage.
            </p>
            <button onClick={() => setCreating(true)} className={primary}>
              <Plus className="size-3.5" /> New cluster
            </button>
          </EmptyPanel>
        )
      ) : (
        <div className="arrive">
          <Overview info={info} clusters={clusters} />
          <ClusterList clusters={clusters} info={info} busy={busy} onUnload={(c) => run(`unload-${c.id}`, () => searchApi.unload(c.id))} />
          <UsageAcross />
        </div>
      )}

      {!offline && deleted.length > 0 && <RecentlyDeleted deleted={deleted} onRestored={refresh} />}
    </AppShell>
  );
}

function Overview({ info, clusters }: { info: SearchInfo; clusters: SearchCluster[] }) {
  const loaded = clusters.filter((c) => c.status.state === "loaded");
  const stored = clusters.reduce((s, c) => s + c.stored_bytes, 0);
  const docs = clusters.reduce((s, c) => s + (c.status.docs ?? c.docs), 0);
  const indices = clusters.reduce((s, c) => s + (c.status.indices ?? c.indices), 0);
  return (
    <div className="mt-6">
      <Stats
        items={[
          {
            label: "Clusters",
            value: clusters.length,
            hint: `${info.caps?.clusters ? `of ${info.caps.clusters} · ` : ""}${loaded.length} loaded · ${clusters.length - loaded.length} asleep`,
          },
          { label: "Indices", value: formatCount(indices), hint: `${formatCount(docs)} documents` },
          {
            label: "Stored",
            value: formatBytes(stored),
            hint: info.cache ? `cache ${formatBytes(info.cache.used_bytes)} of ${formatBytes(info.cache.budget_bytes)}` : "in object storage",
          },
          { label: "Endpoint", value: info.domain ? `*.${info.domain}` : info.http, hint: info.tls ? "HTTPS" : "HTTP" },
        ]}
      />
    </div>
  );
}

/** Usage over the last 30 days summed across the clusters you reach (`GET /v1/search/usage`), each
 * with its month so far and its spend cap. */
function UsageAcross() {
  const [u, setU] = useState<SearchUsageAll | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    searchApi.usageAll(30).then(
      (v) => alive && setU(v),
      (e) => alive && setErr(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, []);
  if (err) return <p className="mt-6 text-[13px] text-danger">{err}</p>;
  if (!u) return null;
  const total = u.total ?? {
    requests: u.clusters.reduce((s, c) => s + c.requests, 0),
    request_cpu_seconds: u.clusters.reduce((s, c) => s + c.request_cpu_seconds, 0),
    cost_usd: u.clusters.reduce((s, c) => s + c.cost.total_usd, 0),
    month_usd: u.clusters.reduce((s, c) => s + c.month_usd, 0),
  };
  return (
    <section className={`${panel} mt-6 overflow-hidden`} aria-label="Usage across clusters">
      <div className="flex flex-wrap items-baseline justify-between gap-3 border-b border-line px-5 py-3">
        <h2 className="text-[13px] font-medium">Usage, last 30 days</h2>
        <span className="text-[12px] text-subtle">
          AWS cost estimate {formatUsd(total.cost_usd)} · this month {formatUsd(total.month_usd)} · {formatCount(total.requests)} requests ·{" "}
          {total.request_cpu_seconds.toFixed(1)} CPU-s
        </span>
      </div>
      {/* Six columns: on a phone the table scrolls sideways (the fade says there's more). */}
      <div className="scroll-fade-x overflow-x-auto">
      <table className="w-full min-w-[560px] text-[13px]">
        <thead className="text-left text-[11px] text-subtle">
          <tr>
            <th className="px-5 py-2 font-normal">Cluster</th>
            <th className="px-3 py-2 text-right font-normal">Requests</th>
            <th className="px-3 py-2 text-right font-normal">Request CPU</th>
            <th className="px-3 py-2 text-right font-normal">30 days</th>
            <th className="px-3 py-2 text-right font-normal">This month</th>
            <th className="px-5 py-2 text-right font-normal">Spend cap</th>
          </tr>
        </thead>
        <tbody>
          {u.clusters.map((c) => (
            <tr key={c.cluster_id} className="border-t border-line">
              <td className="px-5 py-2">
                {c.deleted_at != null ? (
                  <span className="text-muted">
                    {c.name} <span className="text-[11px] text-subtle">{c.purged ? "purged" : "deleted"}</span>
                  </span>
                ) : (
                  <Link href={`/dashboard/search/${c.cluster_id}`} className="hover:underline">
                    {c.name}
                  </Link>
                )}
              </td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">{formatCount(c.requests)}</td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">{c.request_cpu_seconds.toFixed(1)} s</td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">{formatUsd(c.cost.total_usd)}</td>
              <td className="px-3 py-2 text-right font-mono tabular-nums">{formatUsd(c.month_usd)}</td>
              <td className={`px-5 py-2 text-right font-mono tabular-nums ${c.spend_capped_at != null ? "text-danger" : "text-subtle"}`}>
                {c.spend_cap_usd == null ? "—" : `${formatUsd(c.spend_cap_usd)}${c.spend_capped_at != null ? " reached" : ""}`}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      </div>
    </section>
  );
}

function ClusterList({
  clusters,
  info,
  busy,
  onUnload,
}: {
  clusters: SearchCluster[];
  info: SearchInfo;
  busy: string | null;
  onUnload: (c: SearchCluster) => void;
}) {
  return (
    <section className={`${panel} mt-4`}>
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">Clusters</h2>
        <span className="font-mono text-[12px] text-subtle">{clusters.length}</span>
      </div>
      {clusters.map((c) => {
        const why = stoppedDelete(c);
        return (
          why && (
            <p key={c.id} className="border-b border-line px-5 py-3 text-[13px] text-muted">
              <Link href={`/dashboard/search/${c.id}`} className="text-fg hover:underline">
                {c.name}
              </Link>{" "}
              is here again: its {why}
            </p>
          )
        );
      })}
      <ul>
        {clusters.map((c) => {
          const on = c.status.state === "loaded";
          const parent = c.parent_id ? (c.parent_name ?? "deleted cluster") : null;
          return (
            <li key={c.id} className="rise group relative border-b border-line last:border-0">
              <Link
                href={`/dashboard/search/${c.id}`}
                className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-4 gap-y-2 px-5 py-3.5 transition hover:bg-panel-2/60 md:grid-cols-[auto_minmax(0,1.4fr)_minmax(0,1fr)_minmax(0,0.8fr)_auto]"
              >
                <SearchStateDot state={c.status.state} />
                <div className="min-w-0">
                  <p className="flex items-center gap-1.5 truncate text-[13px]">
                    {c.name}
                    {parent && (
                      <span className="flex items-center gap-1 truncate text-[11px] text-subtle">
                        <GitBranch className="size-3.5" /> {parent}
                      </span>
                    )}
                  </p>
                  {/* Wraps on a phone (no hover there to read it), cut with the whole line on hover above. */}
                  <p title={`${c.id} · ${c.flavor} · ${c.url}`} className="font-mono text-[11px] text-subtle [overflow-wrap:anywhere] sm:truncate">
                    {c.id} · {c.flavor} · {c.url}
                  </p>
                </div>
                <div className="hidden min-w-0 font-mono text-[11px] text-subtle md:block">
                  <p className="truncate">
                    <span className={on ? "text-fg" : ""}>{formatCount(c.status.indices ?? c.indices)}</span>{" "}
                    {(c.status.indices ?? c.indices) === 1 ? "index" : "indices"} · {formatCount(c.status.docs ?? c.docs)} {(c.status.docs ?? c.docs) === 1 ? "doc" : "docs"}
                  </p>
                  <p className="truncate" title={keptNote(c.kept_bytes) || undefined}>
                    {formatBytes(c.stored_bytes)} stored{c.kept_bytes > 0 && ` · +${formatBytes(c.kept_bytes)} kept`}
                  </p>
                </div>
                <div className="hidden min-w-0 font-mono text-[11px] text-subtle md:block">
                  <p className="truncate">
                    {on ? `${c.status.in_flight ?? 0} in flight` : c.idle_timeout_s === 0 ? "always loaded" : `sleeps after ${formatDuration(c.idle_timeout_s)}`}
                  </p>
                  <p className="truncate">{c.branches.length} branch{c.branches.length === 1 ? "" : "es"}</p>
                </div>
                <span className="flex items-center gap-2 text-[12px] text-subtle">
                  <span className="hidden w-16 text-right sm:inline">{stateLabel(c.status.state)}</span>
                  <ChevronRight className="size-3.5" />
                </span>
              </Link>
              {on && (
                <button
                  title="Put to sleep now"
                  aria-label={`Put ${c.name} to sleep now`}
                  disabled={busy !== null}
                  onClick={() => onUnload(c)}
                  className="absolute top-1/2 right-12 hidden -translate-y-1/2 rounded-md p-1.5 text-subtle transition group-hover:block hover:bg-panel hover:text-fg focus-visible:block disabled:opacity-40"
                >
                  {busy === `unload-${c.id}` ? <HorizonMark state="thinking" size={14} interactive={false} /> : <Moon className="size-3.5" />}
                </button>
              )}
            </li>
          );
        })}
      </ul>
      <p className="border-t border-line px-5 py-3 text-[12px] text-subtle">
        Point any Elasticsearch client at{" "}
        <span className="font-mono text-muted">{info.domain ? `https://<cluster>.${info.domain}` : `${info.tls ? "https" : "http"}://${info.http}`}</span>{" "}
        with the cluster name as the user.
      </p>
    </section>
  );
}

/** Deleted clusters still kept for restoring, each with its purge date. A restore whose name
 * another cluster took asks for a new one. */
function RecentlyDeleted({ deleted, onRestored }: { deleted: DeletedSearchCluster[]; onRestored: () => Promise<void> }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);

  const restore = async (d: DeletedSearchCluster, name?: string) => {
    setBusy(d.id);
    setError(null);
    try {
      await searchApi.restore(d.id, name);
      setRenaming(null);
      await onRestored();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      setError(msg);
      if (/is taken|isn't free/.test(msg)) setRenaming({ id: d.id, name: renaming?.id === d.id ? renaming.name : `${d.name}-restored` });
    } finally {
      setBusy(null);
    }
  };

  return (
    <section className={`${panel} mt-4`}>
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <h2 className="text-[15px] font-medium">Recently deleted</h2>
        <span className="font-mono text-[12px] text-subtle">{deleted.length}</span>
      </div>
      {error && (
        <div className="border-b border-line px-5 py-3">
          <ErrorNote error={error} />
        </div>
      )}
      <ul>
        {deleted.map((d) => {
          const naming = renaming?.id === d.id ? renaming : null;
          const valid = naming ? NAME_RE.test(naming.name) : true;
          return (
            <li key={d.id} className="rise border-b border-line px-5 py-3.5 last:border-0">
              <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
                <div className="min-w-0 flex-1">
                  <p title={d.name} className="truncate text-[13px] text-muted">{d.name}</p>
                  <p className="truncate font-mono text-[11px] text-subtle">
                    {d.id} · {formatBytes(d.stored_bytes)} kept · deleted {ago(d.deleted_at)} · purged{" "}
                    {new Date(d.purge_at * 1000).toLocaleDateString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}
                  </p>
                </div>
                {!naming && (
                  <button onClick={() => restore(d)} disabled={busy !== null} className={btn}>
                    {busy === d.id ? <span className="shimmer">Restoring…</span> : <><RotateCcw className="size-3.5" /> Restore</>}
                  </button>
                )}
              </div>
              {naming && (
                <form
                  className="mt-3 flex flex-wrap items-center gap-2"
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (valid) restore(d, naming.name);
                  }}
                >
                  <span className="text-[12px] text-subtle">{d.name} isn't free. Restore as</span>
                  <input
                    autoFocus
                    value={naming.name}
                    onChange={(e) => setRenaming({ id: d.id, name: e.target.value.toLowerCase() })}
                    spellCheck={false}
                    className={`${input} min-w-0 flex-1 font-mono text-[12px]`}
                  />
                  <button type="submit" disabled={busy !== null || !valid} className={primary}>
                    {busy === d.id ? <span className="shimmer">Restoring…</span> : "Restore"}
                  </button>
                  <button type="button" onClick={() => setRenaming(null)} className={btn}>
                    Cancel
                  </button>
                  <p className="w-full text-[12px] text-subtle">
                    Same password and API keys; clients use the new name as the user and host label.
                  </p>
                </form>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

function CreateCluster({
  info,
  busy,
  onCreate,
  onCancel,
}: {
  info: SearchInfo;
  busy: boolean;
  /** `backups`: false leaves out the daily backup policy (only offered when the node makes one). */
  onCreate: (name: string, settings: SearchSettings, backups: boolean) => void;
  onCancel: () => void;
}) {
  const [name, setName] = useState("");
  const [settings, setSettings] = useState<SearchSettings>({ ...info.defaults, protected: false });
  const [backups, setBackups] = useState(true);
  const days = info.backup_days;
  const valid = NAME_RE.test(name);
  return (
    <form
      className={`${panel} rise mt-6 space-y-5 p-5`}
      onSubmit={(e) => {
        e.preventDefault();
        if (valid) onCreate(name, settings, days === 0 || backups);
      }}
    >
      <p className="text-[13px] font-medium text-fg">New cluster</p>
      <div className="flex flex-wrap items-center gap-2">
        <input
          aria-label="Cluster name"
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value.toLowerCase())}
          placeholder="cluster-name"
          spellCheck={false}
          className={`${input} min-w-0 flex-1 font-mono text-[12px]`}
        />
        <button type="submit" disabled={busy || !valid} className={primary}>
          {busy ? <span className="shimmer">Creating…</span> : "Create"}
        </button>
        <button type="button" onClick={onCancel} className={btn}>
          Cancel
        </button>
      </div>
      {name && !valid && <p className="text-[12px] text-danger">{NAME_HINT}</p>}
      <SettingsFields value={settings} onChange={setSettings} />
      {days > 0 && (
        <label className="flex items-start gap-2 text-[13px]">
          <input type="checkbox" checked={backups} onChange={(e) => setBackups(e.target.checked)} className="mt-0.5 accent-accent" />
          <span>
            Daily backups, kept {days} day{days === 1 ? "" : "s"}
            <span className="block text-[12px] text-subtle">
              A snapshot policy (<span className="font-mono">cloud-snapshot-policy</span>) you can change or delete under Snapshots.
            </span>
          </span>
        </label>
      )}
      <p className="text-[12px] text-subtle">
        The name is the cluster&apos;s user name and host label, so it can&apos;t change later. It costs roll only while loaded:
        memory at {info.pricing.usd_per_gib_hour} USD per GiB-hour and the CPU its requests take at {info.pricing.usd_per_vcpu_hour} USD per
        vCPU-hour, plus S3 storage at {info.pricing.usd_per_gb_month_s3} USD per GB-month (AWS list prices, not a price).
      </p>
    </form>
  );
}
