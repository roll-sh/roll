import { HorizonMark } from "@roll/brand";
import { ArrowLeft, CloudDownload, Database, FileUp, GitBranch, History, KeyRound, Moon, Plus, RefreshCw, Trash2, Undo2 } from "lucide-react";
import { Link } from "@/components/link";
import { useNavigate } from "@tanstack/react-router";
import { Suspense, useCallback, useEffect, useState } from "react";
import { parseAllowList } from "@/lib/apps-api";
import { formatBytes, formatUsd } from "@/lib/roll-api";
import {
  formatCount,
  formatDuration,
  formatWindow,
  NAME_HINT,
  NAME_RE,
  ResetRefused,
  searchApi,
  type SearchCluster,
  type SearchIndex,
  type SearchInfo,
  type SearchSettings,
  type SearchUsage,
  type UndoCopy,
} from "@/lib/search-api";
import { earliestMoment, historyChoices, inTime, windowWords } from "@/lib/search-history";
import { Dialog } from "../agents/ui/dialog";
import { AppShell } from "../app-shell";
import { SkeletonPanel } from "../loading";
import { onDemand, useWarm } from "../on-demand";
import { formatTime, fromLocalInput, now, POLL_MS, Segmented, toLocalInput } from "../redis/shared";
import { ago, btn, Confirm, Connecting, CopyButton, EmptyPanel, ErrorNote, input, Offline, Panel, pressable, primary, Stats, useCopy } from "../ui";
import { DataStreams } from "./data-streams";
import { ImportPanel } from "./import";
import { MigratePanel } from "./migrate";
import { NewIndexPanel } from "./new-index";
import { Templates } from "./templates";
import { ApiKeys } from "./api-keys";
import { BrowserSearch } from "./browser";
import { AuditLog } from "./audit-log";
import { IndexBrowser } from "./index-browser";
import { SampleData } from "./sample-data";
import { Remotes } from "./remotes";
import { CredentialsOnce, keptNote, SearchStateDot, settingsOf, SettingsFields, stateLabel, useAction, useSearchClusters, type Run } from "./shared";
import { presentSamples, type SampleId } from "@/lib/search-samples";

const TABS = ["overview", "indices", "discover", "console", "playground", "analyze", "relevance", "inference", "pipelines", "alerts", "snapshots", "connectors", "branches", "performance", "usage", "settings"] as const;
type Tab = (typeof TABS)[number];

/** Placeholder while the route's params resolve. */
export function SearchClusterLoading() {
  return (
    <AppShell crumb="Search">
      <Connecting shape="detail" />
    </AppShell>
  );
}

// The tabs past Overview, Indices, Branches, Usage and Settings: most of the page's code.
const AnalyzeTab = onDemand(() => import("./analyze").then((m) => m.AnalyzeTab));
const InferenceTab = onDemand(() => import("./inference").then((m) => m.InferenceTab));
const ConnectorsTab = onDemand(() => import("./connectors").then((m) => m.ConnectorsTab));
const SearchConsole = onDemand(() => import("./console").then((m) => m.SearchConsole));
const DiscoverTab = onDemand(() => import("./discover").then((m) => m.DiscoverTab));
const WatcherTab = onDemand(() => import("./watcher").then((m) => m.WatcherTab));
const PerformanceTab = onDemand(() => import("./performance").then((m) => m.PerformanceTab));
const Playground = onDemand(() => import("./playground").then((m) => m.Playground));
const PipelinesTab = onDemand(() => import("./pipelines").then((m) => m.PipelinesTab));
const RelevanceTab = onDemand(() => import("./relevance").then((m) => m.RelevanceTab));
const SnapshotsTab = onDemand(() => import("./snapshots").then((m) => m.SnapshotsTab));
const TAB_CODE = [AnalyzeTab, InferenceTab, ConnectorsTab, SearchConsole, DiscoverTab, WatcherTab, PerformanceTab, Playground, PipelinesTab, RelevanceTab, SnapshotsTab];

export function SearchClusterPage({ id }: { id: string }) {
  const navigate = useNavigate();
  const { info, clusters, offline, refresh } = useSearchClusters();
  const { busy, error, setError, run } = useAction(refresh);
  const [tab, setTabRaw] = useState<Tab>("overview");
  const [revealed, setRevealed] = useState<SearchCluster | null>(null);
  const [restoring, setRestoring] = useState(false);
  const [restored, setRestored] = useState<Restored | null>(null);
  // A request handed to the console from another tab (the index browser); `n` re-applies it.
  const [prefill, setPrefill] = useState<{ text: string; n: number } | null>(null);
  // Sample datasets loaded from this page, so the Overview keeps its first queries once it has indices.
  const [samples, setSamples] = useState<ReadonlySet<SampleId>>(new Set());
  const [scrollTo, setScrollTo] = useState<string | null>(null);

  useEffect(() => {
    if (!scrollTo) return;
    const el = document.getElementById(scrollTo);
    if (!el) return;
    const reduce = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    el.scrollIntoView({ behavior: reduce ? "auto" : "smooth", block: "start" });
    setScrollTo(null);
  });

  useEffect(() => {
    // A tab's own state may follow its name (`#discover?view=…`).
    const h = window.location.hash.slice(1).split("?")[0] as Tab;
    if (TABS.includes(h)) setTabRaw(h);
  }, []);
  useWarm(TAB_CODE, !!info);
  const setTab = (t: Tab) => {
    setTabRaw(t);
    setError(null);
    window.history.replaceState(null, "", t === "overview" ? window.location.pathname : `#${t}`);
  };

  const cluster = clusters?.find((c) => c.id === id || c.name === id) ?? null;
  const crumb = (
    <>
      <Link href="/dashboard/search" className="text-muted hover:text-fg">
        Search
      </Link>{" "}
      <span className="text-subtle">/</span> {cluster?.name ?? id}
    </>
  );

  // Once it has loaded, the page keeps its data while rolld is away (the shell says so).
  if (offline && !cluster) {
    return (
      <AppShell crumb={crumb}>
        <Offline />
      </AppShell>
    );
  }
  if (!clusters || !info) {
    return (
      <AppShell crumb={crumb}>
        <Connecting shape="detail" />
      </AppShell>
    );
  }
  if (!cluster) {
    return (
      <AppShell crumb={crumb}>
        <EmptyPanel>
          <HorizonMark state="sleep" size={40} />
          <h2 className="text-[15px] font-medium">No search cluster {id}</h2>
          <p className="max-w-md text-[13px] text-muted">It may have been deleted, or the link is wrong.</p>
          <Link href="/dashboard/search" className={btn}>
            <ArrowLeft className="size-3.5" /> All clusters
          </Link>
        </EmptyPanel>
      </AppShell>
    );
  }

  const loaded = cluster.status.state === "loaded";
  const openConsole = (text: string) => {
    setPrefill((p) => ({ text, n: (p?.n ?? 0) + 1 }));
    setTab("console");
  };
  const sampleProps = {
    samples,
    onSamples: (id: SampleId, on: boolean) => {
      setSamples((s) => {
        const next = new Set(s);
        if (on) next.add(id);
        else next.delete(id);
        return next;
      });
      // The Overview's figures follow at once rather than on the next poll.
      refresh();
    },
    onOpenConsole: openConsole,
    onManageKeys: () => {
      setTab("settings");
      setScrollTo("api-keys");
    },
    onBrowserKeys: () => {
      setTab("settings");
      setScrollTo("browser-search");
    },
  };

  return (
    <AppShell
      crumb={crumb}
      actions={
        <>
          <button
            onClick={() => setRestoring(true)}
            disabled={busy !== null}
            className={`${btn} shrink-0`}
            title="Put its data back to how it was at an earlier moment"
          >
            <History className="size-3.5" strokeWidth={1.5} />
            Restore to a moment
          </button>
          {loaded && (
            <button
              onClick={() => run("unload", () => searchApi.unload(cluster.id))}
              disabled={busy !== null}
              className={`${btn} shrink-0`}
              title="Unload from memory now; the next request wakes it"
            >
              {busy === "unload" ? <HorizonMark state="thinking" size={14} interactive={false} /> : <Moon className="size-3.5" />}
              Sleep now
            </button>
          )}
        </>
      }
    >
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div className="min-w-0">
          <h1 title={cluster.name} className="truncate text-2xl font-semibold tracking-[-0.04em]">{cluster.name}</h1>
          <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[13px] text-muted">
            <SearchStateDot state={cluster.status.state} />
            <span>{stateLabel(cluster.status.state)}</span>
            <span className="text-subtle">·</span>
            <span className="font-mono text-[12px] text-subtle">{cluster.id}</span>
            {cluster.parent_id && (
              <>
                <span className="text-subtle">·</span>
                <span className="flex items-center gap-1 text-[12px] text-subtle">
                  <GitBranch className="size-3.5" /> branch of{" "}
                  {cluster.parent_name ? (
                    <Link href={`/dashboard/search/${cluster.parent_id}`} className="text-accent hover:underline">
                      {cluster.parent_name}
                    </Link>
                  ) : (
                    <span className="font-mono">{cluster.parent_id} (deleted)</span>
                  )}
                  {cluster.parent_at != null && <> as of {formatTime(cluster.parent_at)}</>}
                </span>
              </>
            )}
            {cluster.expires_at != null && (
              <>
                <span className="text-subtle">·</span>
                <span className="text-[12px] text-subtle" title={`Deleted at ${formatTime(cluster.expires_at)}`}>
                  undo copy, deleted <span className="font-mono">{inTime(cluster.expires_at, now())}</span>
                </span>
                <button
                  onClick={() => run("keep", () => searchApi.update(cluster.id, { expires_at: null }))}
                  disabled={busy !== null}
                  className={`${btn} py-0.5`}
                  title="Keep this copy for good: it becomes an ordinary branch"
                >
                  {busy === "keep" ? <span className="shimmer">Keeping…</span> : "Keep"}
                </button>
              </>
            )}
          </p>
        </div>
        <p className="font-mono text-[11px] text-subtle">
          {cluster.flavor} {cluster.flavor === "opensearch" ? info.opensearch_version : info.version} · {cluster.region} · created{" "}
          {ago(cluster.created_at)}
        </p>
      </div>

      {/* overflow-x-auto turns overflow-y to auto too: a tab overlapping the hairline (-mb-px)
          would make the bar scroll by a pixel and show a scrollbar on classic-scrollbar systems. */}
      <nav className="mt-6 flex gap-1 overflow-x-auto scroll-fade-x overflow-y-hidden border-b border-line" aria-label="Cluster sections">
        {TABS.filter((t) => t !== "alerts" || cluster.flavor !== "opensearch").map((t) => (
          <button
            key={t}
            onClick={() => setTab(t)}
            aria-current={t === tab ? "page" : undefined}
            className={`shrink-0 border-b px-3 py-2 text-[13px] capitalize transition ${
              t === tab ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"
            }`}
          >
            {t}
            {t === "branches" && cluster.branches.length > 0 && (
              <span className="ml-1.5 font-mono text-[11px] text-subtle">{cluster.branches.length}</span>
            )}
          </button>
        ))}
      </nav>

      <ErrorNote error={error} />
      {revealed && <CredentialsOnce cluster={revealed} title={`New password for ${revealed.name}`} onDone={() => setRevealed(null)} />}
      {restored && (
        <RestoredNote
          cluster={cluster}
          restored={restored}
          busy={busy}
          onUndo={async (undo) => {
            const r = await run("undo", () => searchApi.reset(cluster.id, { from: undo.id }));
            if (r) setRestored({ kind: "undone", undo });
          }}
          onDone={() => setRestored(null)}
        />
      )}
      {restoring && (
        <RestoreDialog
          cluster={cluster}
          busy={busy === "reset"}
          onClose={() => setRestoring(false)}
          onRestore={async (at) => {
            let pending = false;
            const r = await run("reset", async () => {
              try {
                return await searchApi.reset(cluster.id, { at });
              } catch (e) {
                // Recorded, not refused: it applies on the cluster's next load.
                if (e instanceof ResetRefused && e.reset === "pending") {
                  pending = true;
                  return null;
                }
                throw e;
              }
            });
            setRestoring(false);
            if (pending) setRestored({ kind: "pending", at });
            else if (r) setRestored({ kind: "applied", at, undo: r.undo ?? null });
          }}
        />
      )}

      <div className="mt-6">
        <Suspense fallback={<SkeletonPanel rows={6} />}>
          {tab === "overview" && <OverviewTab cluster={cluster} info={info} {...sampleProps} />}
          {tab === "indices" && <IndicesTab key={cluster.id} cluster={cluster} {...sampleProps} />}
          {tab === "discover" && <DiscoverTab key={cluster.id} cluster={cluster} onOpenConsole={openConsole} />}
          {tab === "console" && <SearchConsole key={cluster.id} cluster={cluster} prefill={prefill} />}
          {tab === "playground" && <Playground key={cluster.id} cluster={cluster} onOpenInference={() => setTab("inference")} />}
          {tab === "analyze" && <AnalyzeTab key={cluster.id} cluster={cluster} />}
          {tab === "relevance" && (
            <RelevanceTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "inference" && (
            <InferenceTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "connectors" && (
            <ConnectorsTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "pipelines" && (
            <PipelinesTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "alerts" && cluster.flavor !== "opensearch" && <WatcherTab key={cluster.id} cluster={cluster} onOpenConsole={openConsole} />}
          {tab === "snapshots" && (
            <SnapshotsTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "branches" && (
            <BranchesTab
              cluster={cluster}
              clusters={clusters}
              busy={busy}
              run={run}
              onCreated={setRevealed}
            />
          )}
          {tab === "performance" && (
            <PerformanceTab
              key={cluster.id}
              cluster={cluster}
              onOpenConsole={openConsole}
            />
          )}
          {tab === "usage" && <UsageTab cluster={cluster} info={info} busy={busy} run={run} />}
          {tab === "settings" && (
            <SettingsTab
              key={cluster.id}
              cluster={cluster}
              info={info}
              busy={busy}
              run={run}
              onRotated={setRevealed}
              retentionS={info.deleted_retention_s}
              onDeleted={() => navigate({ href: "/dashboard/search" })}
            />
          )}
        </Suspense>
      </div>
    </AppShell>
  );
}

// --- Overview ----------------------------------------------------------------------------------

/** What the Overview and Indices tabs need for sample data. */
interface SampleProps {
  samples: ReadonlySet<SampleId>;
  onSamples: (id: SampleId, loaded: boolean) => void;
  onOpenConsole: (text: string) => void;
  onManageKeys: () => void;
  /** Settings → Browser search (a browser key for an app preset's application). */
  onBrowserKeys: () => void;
}

function OverviewTab({ cluster, info, samples, onSamples, onOpenConsole, onManageKeys }: { cluster: SearchCluster; info: SearchInfo } & SampleProps) {
  const st = cluster.status;
  const on = st.state === "loaded";
  const empty = (st.indices ?? cluster.indices) === 0;
  // Once offered, the panel stays while the tab is open: a key made there adds a system index,
  // and removing a dataset shouldn't take the panel (and the key shown in it) away.
  const [offered] = useState(empty);
  return (
    <div className="space-y-4">
      <Stats
        items={[
          {
            label: "State",
            value: stateLabel(st.state),
            hint: on
              ? cluster.idle_timeout_s === 0
                ? "always loaded"
                : `sleeps after ${formatDuration(cluster.idle_timeout_s)} without requests`
              : st.wakes_at
                ? `wakes on the next request, or at ${formatTime(st.wakes_at)} for a background job`
                : "wakes on the next request",
          },
          { label: "Indices", value: formatCount(st.indices ?? cluster.indices), hint: `${formatCount(st.docs ?? cluster.docs)} documents` },
          {
            label: "Stored",
            value: formatBytes(cluster.stored_bytes),
            hint: [
              cluster.parent_id ? `${formatBytes(cluster.own_bytes ?? 0)} its own, the rest shared with its parent` : "segments in object storage",
              keptNote(cluster.kept_bytes),
            ]
              .filter(Boolean)
              .join(" · "),
          },
          { label: "In flight", value: on ? formatCount(st.in_flight ?? 0) : "0", hint: `limit ${cluster.max_in_flight} · bodies to ${cluster.max_body_mb} MB` },
        ]}
      />
      {(offered || empty || samples.size > 0) && (
        <SampleData cluster={cluster} present={samples} onChanged={onSamples} onOpenConsole={onOpenConsole} onManageKeys={onManageKeys} />
      )}
      <div className="grid gap-4 lg:grid-cols-5">
        <Connection cluster={cluster} info={info} />
        <Quickstart cluster={cluster} />
      </div>
    </div>
  );
}

function Connection({ cluster, info }: { cluster: SearchCluster; info: SearchInfo }) {
  const { copied, copy } = useCopy();
  const rows = [
    { id: "url", label: "URL", value: cluster.url },
    { id: "user", label: "Username", value: cluster.username },
  ];
  return (
    <Panel title="Connect" className="lg:col-span-2">
      <div className="space-y-4 px-5 py-4">
        {rows.map((r) => (
          <div key={r.id} className="space-y-1">
            <p className="text-[12px] text-subtle">{r.label}</p>
            <div className="flex items-center gap-1 rounded-lg border border-line bg-bg px-2.5 py-2">
              <code title={r.value} className="min-w-0 flex-1 truncate font-mono text-[11px]">{r.value}</code>
              <CopyButton id={r.id} text={r.value} copied={copied} onCopy={copy} />
            </div>
          </div>
        ))}
        <div className="space-y-1">
          <p className="text-[12px] text-subtle">Password</p>
          <p className="text-[12px] text-muted">
            Shown once, when the cluster was created
            {cluster.password_rotated_at ? ` (last rotated ${ago(cluster.password_rotated_at)})` : ""}. Lost it? Rotate it
            in Settings.
          </p>
        </div>
        <p className="text-[11px] text-subtle">
          Basic auth with the cluster name as the user{info.domain ? ", or any user at the cluster's own host" : ""}. Also
          accepted: <span className="font-mono">Bearer {cluster.username}_&lt;password&gt;</span> and{" "}
          <span className="font-mono">ApiKey</span> credentials.
        </p>
      </div>
    </Panel>
  );
}

const CLIENTS = ["curl", "python", "javascript", "go", "ruby"] as const;

function snippet(client: (typeof CLIENTS)[number], c: SearchCluster) {
  return c.flavor === "opensearch" ? openSearchSnippet(client, c) : elasticSnippet(client, c);
}

/** Quickstarts with OpenSearch's own clients (Elasticsearch's 8+ clients refuse a server that
 * isn't Elasticsearch). */
function openSearchSnippet(client: (typeof CLIENTS)[number], c: SearchCluster) {
  const url = c.url;
  const user = c.username;
  switch (client) {
    case "curl":
      return `curl -u ${user}:$OPENSEARCH_PASSWORD ${url}/_cluster/health

curl -u ${user}:$OPENSEARCH_PASSWORD -X PUT ${url}/products/_doc/1 \\
  -H 'content-type: application/json' -d '{"title": "Trail running shoes"}'

curl -u ${user}:$OPENSEARCH_PASSWORD "${url}/products/_search?q=title:shoes"`;
    case "python":
      return `# pip install opensearch-py
import os
from opensearchpy import OpenSearch

client = OpenSearch(hosts=["${url}"], http_auth=("${user}", os.environ["OPENSEARCH_PASSWORD"]))
client.index(index="products", id="1", body={"title": "Trail running shoes"}, refresh=True)
print(client.search(index="products", body={"query": {"match": {"title": "shoes"}}})["hits"])`;
    case "javascript":
      return `// npm i @opensearch-project/opensearch
import { Client } from "@opensearch-project/opensearch";

const client = new Client({
  node: "${url}",
  auth: { username: "${user}", password: process.env.OPENSEARCH_PASSWORD },
});
await client.index({ index: "products", id: "1", body: { title: "Trail running shoes" }, refresh: true });
console.log((await client.search({ index: "products", body: { query: { match: { title: "shoes" } } } })).body.hits);`;
    case "go":
      return `// go get github.com/opensearch-project/opensearch-go/v4
client, _ := opensearchapi.NewClient(opensearchapi.Config{
  Client: opensearch.Config{
    Addresses: []string{"${url}"},
    Username:  "${user}",
    Password:  os.Getenv("OPENSEARCH_PASSWORD"),
  },
})
info, _ := client.Info(context.Background(), nil)
fmt.Println(info)`;
    case "ruby":
      return `# gem install opensearch-ruby
require "opensearch"

client = OpenSearch::Client.new(url: "${url}", user: "${user}", password: ENV["OPENSEARCH_PASSWORD"])
client.index(index: "products", id: 1, body: { title: "Trail running shoes" }, refresh: true)
puts client.search(index: "products", q: "title:shoes")["hits"]`;
  }
}

function elasticSnippet(client: (typeof CLIENTS)[number], c: SearchCluster) {
  const url = c.url;
  const user = c.username;
  switch (client) {
    case "curl":
      return `curl -u ${user}:$ELASTICSEARCH_PASSWORD ${url}/_cluster/health

curl -u ${user}:$ELASTICSEARCH_PASSWORD -X PUT ${url}/products/_doc/1 \\
  -H 'content-type: application/json' -d '{"title": "Trail running shoes"}'

curl -u ${user}:$ELASTICSEARCH_PASSWORD "${url}/products/_search?q=title:shoes"`;
    case "python":
      return `# pip install elasticsearch
import os
from elasticsearch import Elasticsearch

es = Elasticsearch("${url}", basic_auth=("${user}", os.environ["ELASTICSEARCH_PASSWORD"]))
es.index(index="products", id="1", document={"title": "Trail running shoes"}, refresh=True)
print(es.search(index="products", query={"match": {"title": "shoes"}})["hits"])`;
    case "javascript":
      return `// npm i @elastic/elasticsearch
import { Client } from "@elastic/elasticsearch";

const es = new Client({
  node: "${url}",
  auth: { username: "${user}", password: process.env.ELASTICSEARCH_PASSWORD },
});
await es.index({ index: "products", id: "1", document: { title: "Trail running shoes" }, refresh: true });
console.log((await es.search({ index: "products", query: { match: { title: "shoes" } } })).hits);`;
    case "go":
      return `// go get github.com/elastic/go-elasticsearch/v9
es, _ := elasticsearch.NewClient(elasticsearch.Config{
  Addresses: []string{"${url}"},
  Username:  "${user}",
  Password:  os.Getenv("ELASTICSEARCH_PASSWORD"),
})
res, _ := es.Info()
fmt.Println(res)`;
    case "ruby":
      return `# gem install elasticsearch (or searchkick: ELASTICSEARCH_URL)
require "elasticsearch"

es = Elasticsearch::Client.new(url: "${url}", user: "${user}", password: ENV["ELASTICSEARCH_PASSWORD"])
es.index(index: "products", id: 1, body: { title: "Trail running shoes" }, refresh: true)
puts es.search(index: "products", q: "title:shoes")["hits"]`;
  }
}

function Quickstart({ cluster }: { cluster: SearchCluster }) {
  const [client, setClient] = useState<(typeof CLIENTS)[number]>("curl");
  const { copied, copy } = useCopy();
  const text = snippet(client, cluster);
  return (
    <Panel title="Quickstart" className="lg:col-span-3" aside={<CopyButton id="snippet" text={text} copied={copied} onCopy={copy} />}>
      <div className="flex gap-1 overflow-x-auto scroll-fade-x border-b border-line px-4 py-2">
        {CLIENTS.map((c) => (
          <button
            key={c}
            onClick={() => setClient(c)}
            className={`shrink-0 rounded-md px-2 py-1 font-mono text-[11px] transition ${
              c === client ? "bg-panel-2 text-fg" : "text-subtle hover:text-fg"
            }`}
          >
            {c}
          </button>
        ))}
      </div>
      {/* It scrolls sideways, so the keyboard can reach it to scroll (axe scrollable-region-focusable). */}
      <pre tabIndex={0} aria-label={`Quickstart: ${client}`} className="min-h-56 flex-1 overflow-x-auto px-5 py-4 font-mono text-[12px] leading-relaxed text-muted outline-none focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset">{text}</pre>
    </Panel>
  );
}

// --- Indices -----------------------------------------------------------------------------------

function healthDot(h: string) {
  if (h === "green") return "bg-ok";
  if (h === "red") return "bg-danger";
  return "bg-accent";
}

function IndicesTab({ cluster, samples, onSamples, onOpenConsole, onManageKeys, onBrowserKeys }: { cluster: SearchCluster } & SampleProps) {
  const [rows, setRows] = useState<SearchIndex[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [importing, setImporting] = useState(false);
  const [creating, setCreating] = useState(false);
  const [migrating, setMigrating] = useState(false);
  const [sampling, setSampling] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setRows(await searchApi.indices(cluster.id));
      setErr(null);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [cluster.id]);

  // Listing wakes the cluster, so it's loaded once and on demand rather than polled.
  useEffect(() => {
    load();
  }, [load]);

  const hidden = rows?.filter((r) => r.index.startsWith(".")).length ?? 0;
  const open = rows?.find((r) => r.index === selected) ?? null;
  return (
    <div className="space-y-4">
      {sampling && (
        <SampleData
          cluster={cluster}
          present={rows ? presentSamples(rows.map((r) => r.index)) : samples}
          onChanged={(id, on) => {
            onSamples(id, on);
            load();
          }}
          onOpenConsole={onOpenConsole}
          onManageKeys={onManageKeys}
          onClose={() => setSampling(false)}
        />
      )}
      <Panel
        title="Indices"
        aside={
          <span className="flex gap-2">
            <button onClick={() => setCreating(true)} disabled={creating} className={btn} title="Create an index with its fields mapped" aria-label="New index">
              <Plus className="size-3.5" /> <span className="hidden sm:inline">New index</span>
            </button>
            <button onClick={() => setImporting(true)} disabled={importing} className={btn} title="Index a JSON, NDJSON or CSV file" aria-label="Import">
              <FileUp className="size-3.5" /> <span className="hidden sm:inline">Import</span>
            </button>
            <button onClick={() => setMigrating(true)} disabled={migrating} className={btn} title="Migrate from Elasticsearch, OpenSearch, Algolia, Typesense or Meilisearch" aria-label="Migrate into roll">
              <CloudDownload className="size-3.5" /> <span className="hidden sm:inline">Migrate</span>
            </button>
            <button onClick={() => setSampling(true)} disabled={sampling} className={btn} title="Load a generated dataset and try queries on it" aria-label="Sample data">
              <Database className="size-3.5" /> <span className="hidden sm:inline">Sample data</span>
            </button>
            <button onClick={load} disabled={loading} className={btn}>
              <RefreshCw className={`size-3.5 ${loading ? "animate-spin motion-reduce:animate-none" : ""}`} /> Refresh
            </button>
          </span>
        }
      >
        {err && <p className="px-5 py-4 text-[13px] text-danger">{err}</p>}
        {rows === null && !err ? (
          <p className="px-5 py-6 text-[13px] text-subtle">
            <span className="shimmer">{cluster.status.state === "loaded" ? "Listing indices…" : "Waking the cluster…"}</span>
          </p>
        ) : rows && rows.length === 0 ? (
          <p className="px-5 py-6 text-[13px] text-muted">
            No indices yet.{" "}
            <button onClick={() => setImporting(true)} className="text-accent hover:underline">
              Import a file
            </button>
            ,{" "}
            <button onClick={() => setMigrating(true)} className="text-accent hover:underline">
              migrate from Elasticsearch or OpenSearch
            </button>
            ,{" "}
            <button onClick={() => setCreating(true)} className="text-accent hover:underline">
              create one with its fields
            </button>
            ,{" "}
            <button onClick={() => setSampling(true)} className="text-accent hover:underline">
              load sample data
            </button>
            , or index a document with any client: indices are created on the first write.
          </p>
        ) : (
          rows && (
            <div className="scroll-fade-x overflow-x-auto">
              <table className="w-full text-[13px]">
                <thead>
                  <tr className="border-b border-line text-left text-[11px] text-subtle">
                    <th className="px-5 py-2 font-normal">Index</th>
                    <th className="px-3 py-2 font-normal">Health</th>
                    <th className="px-3 py-2 text-right font-normal">Shards</th>
                    <th className="px-3 py-2 text-right font-normal">Docs</th>
                    <th className="px-3 py-2 text-right font-normal">Deleted</th>
                    <th className="px-5 py-2 text-right font-normal">Size</th>
                  </tr>
                </thead>
                <tbody>
                  {rows.map((r) => (
                    <tr
                      key={r.uuid || r.index}
                      {...pressable(() => setSelected(r.index === selected ? null : r.index))}
                      aria-selected={r.index === selected}
                      className={`rise cursor-pointer border-b border-line transition last:border-0 hover:bg-panel-2/60 ${
                        r.index === selected ? "bg-panel-2" : ""
                      }`}
                    >
                      <td className="max-w-80 truncate px-5 py-2.5 font-mono text-[12px]" title={r.uuid}>
                        <button
                          onClick={(e) => {
                            e.stopPropagation();
                            setSelected(r.index === selected ? null : r.index);
                          }}
                          className="max-w-full truncate text-left hover:underline"
                        >
                          {r.index}
                        </button>
                        {r.status === "close" && <span className="ml-2 text-[11px] text-subtle">closed</span>}
                      </td>
                      <td className="px-3 py-2.5">
                        <span className="flex items-center gap-1.5 text-[12px] text-muted">
                          <span className={`inline-block size-2 rounded-full ${healthDot(r.health)}`} />
                          {r.health}
                        </span>
                      </td>
                      <td className="px-3 py-2.5 text-right font-mono text-[12px] tabular-nums">
                        {r.primaries ?? "—"}
                        <span className="text-subtle"> · {r.replicas ?? "—"}r</span>
                      </td>
                      <td className="px-3 py-2.5 text-right font-mono text-[12px] tabular-nums">{formatCount(r.docs)}</td>
                      <td className="px-3 py-2.5 text-right font-mono text-[12px] text-subtle tabular-nums">{formatCount(r.deleted_docs)}</td>
                      <td className="px-5 py-2.5 text-right font-mono text-[12px] tabular-nums">{formatBytes(r.size_bytes)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )
        )}
        <p className="border-t border-line px-5 py-3 text-[12px] text-subtle">
          Replicas are reported as Elasticsearch reports them on one node; durability comes from object storage, so yellow
          is expected.{hidden > 0 && ` ${hidden} hidden or system ${hidden === 1 ? "index" : "indices"} included.`} Select an
          index to browse its documents, mapping and settings.
        </p>
      </Panel>
      {rows && <DataStreams cluster={cluster} indices={rows} onSelect={setSelected} />}
      {rows && <Templates cluster={cluster} onOpenConsole={onOpenConsole} />}
      {creating && (
        <NewIndexPanel
          cluster={cluster}
          existing={rows?.map((r) => r.index) ?? []}
          onClose={() => setCreating(false)}
          onMade={() => void load()}
          onOpenConsole={onOpenConsole}
          onBrowserKeys={onBrowserKeys}
          onCreated={async (index) => {
            setCreating(false);
            await load();
            setSelected(index);
          }}
        />
      )}
      {migrating && <MigratePanel cluster={cluster} existing={rows?.map((r) => r.index) ?? []} onClose={() => setMigrating(false)} onChanged={load} />}
      {importing && (
        <ImportPanel
          cluster={cluster}
          existing={rows?.map((r) => r.index) ?? []}
          onClose={() => setImporting(false)}
          onImported={async (index) => {
            await load();
            setSelected(index);
          }}
        />
      )}
      {open && (
        <IndexBrowser
          key={open.index}
          cluster={cluster}
          index={open}
          onClose={() => setSelected(null)}
          onDeleted={() => {
            setSelected(null);
            load();
          }}
          onChanged={load}
          onOpenConsole={onOpenConsole}
        />
      )}
    </div>
  );
}

// --- Branches ------------------------------------------------------------------------------------

function BranchesTab({
  cluster,
  clusters,
  busy,
  run,
  onCreated,
}: {
  cluster: SearchCluster;
  /** Every cluster the page knows, for what a branch reference doesn't carry (an undo copy's expiry). */
  clusters: SearchCluster[];
  busy: string | null;
  run: Run;
  onCreated: (b: SearchCluster) => void;
}) {
  const [name, setName] = useState(`${cluster.name}-dev`.slice(0, 63));
  const [mode, setMode] = useState<"now" | "past">("now");
  const history = cluster.history_window_s;
  const earliest = earliestMoment(cluster, now());
  const [at, setAt] = useState(() => Math.max(earliest, now() - 900));
  const valid = NAME_RE.test(name);

  return (
    <div className="grid items-start gap-4 lg:grid-cols-5">
      <Panel title="Branches" aside={<span className="font-mono text-[12px] text-subtle">{cluster.branches.length}</span>} className="lg:col-span-3">
        {cluster.branches.length === 0 ? (
          <p className="px-5 py-6 text-[13px] text-muted">
            No branches yet. A branch is a new cluster with this one&apos;s indices as of now or a point in time — instant,
            because segments are shared, not copied. Use one per preview environment.
          </p>
        ) : (
          <ul>
            {cluster.branches.map((b) => {
              const expires = clusters.find((c) => c.id === b.id)?.expires_at ?? null;
              return (
              <li key={b.id} className="rise border-b border-line last:border-0">
                <Link href={`/dashboard/search/${b.id}`} className="flex items-center gap-3 px-5 py-3 transition hover:bg-panel-2/60">
                  <GitBranch className="size-3.5 text-subtle" />
                  <div className="min-w-0 flex-1">
                    <p title={b.name} className="truncate text-[13px]">{b.name}</p>
                    <p className="font-mono text-[11px] text-subtle">
                      {b.id} · data as of {b.parent_at != null ? formatTime(b.parent_at) : "—"}
                      {expires != null && <> · undo copy, deleted {inTime(expires, now())}</>}
                    </p>
                  </div>
                  <span className="text-[12px] text-subtle">{ago(b.created_at)}</span>
                </Link>
              </li>
              );
            })}
          </ul>
        )}
      </Panel>

      <Panel title="New branch" className="lg:col-span-2">
        <form
          className="space-y-4 px-5 py-4"
          onSubmit={async (e) => {
            e.preventDefault();
            if (!valid) return;
            const b = await run("branch", () => searchApi.branch(cluster.id, name, mode === "past" ? at : undefined));
            if (b) onCreated(b);
          }}
        >
          <label className="block space-y-1">
            <span className="block text-[11px] text-subtle">Name</span>
            <input
              value={name}
              onChange={(e) => setName(e.target.value.toLowerCase())}
              spellCheck={false}
              className={`${input} w-full font-mono text-[12px]`}
            />
            {name && !valid && <span className="block text-[11px] text-danger">{NAME_HINT}</span>}
          </label>
          <div className="space-y-2">
            <span className="block text-[11px] text-subtle">Data from</span>
            <Segmented
              value={mode}
              options={[
                { label: "now", value: "now" },
                { label: "a point in time", value: "past" },
              ]}
              onChange={setMode}
            />
          </div>
          {mode === "past" &&
            (history === 0 ? (
              <p className="text-[12px] text-muted">
                {cluster.history_s === 0 ? "This cluster keeps no history (Settings → History)." : "This node keeps no history (rolld --search-history 0)."}
              </p>
            ) : (
              <div className="space-y-2">
                <input
                  type="datetime-local"
                  step={1}
                  value={toLocalInput(at)}
                  min={toLocalInput(earliest)}
                  max={toLocalInput(now())}
                  onChange={(e) => {
                    const t = fromLocalInput(e.target.value);
                    if (t != null) setAt(t);
                  }}
                  className={`${input} w-full font-mono text-[12px]`}
                />
                <p className="text-[11px] text-subtle">
                  Window: {formatTime(earliest)} → now ({windowWords(history)} of history)
                </p>
              </div>
            ))}
          <button type="submit" disabled={busy !== null || !valid || (mode === "past" && history === 0)} className={primary}>
            {busy === "branch" ? (
              <span className="shimmer">Branching…</span>
            ) : (
              <>
                <GitBranch className="size-3.5" /> Create branch
              </>
            )}
          </button>
          <p className="text-[11px] text-subtle">The branch gets its own password, shown once.</p>
        </form>
      </Panel>
    </div>
  );
}

// --- Restore to a moment ------------------------------------------------------------------------

/** What the last reset on this page did. */
type Restored =
  | { kind: "applied"; at: number; undo: UndoCopy | null }
  | { kind: "pending"; at: number }
  | { kind: "undone"; undo: UndoCopy };

/** Picks a moment inside the cluster's history window and resets the cluster to it, in place. */
function RestoreDialog({
  cluster,
  busy,
  onRestore,
  onClose,
}: {
  cluster: SearchCluster;
  busy: boolean;
  onRestore: (at: number) => void;
  onClose: () => void;
}) {
  const t = now();
  const earliest = earliestMoment(cluster, t);
  const [at, setAt] = useState(() => Math.min(t, Math.max(earliest + 60, t - 900)));
  const close = () => !busy && onClose();
  const none = cluster.history_window_s === 0;
  // Made (or restored) moments ago: nothing earlier to go back to yet.
  const empty = !none && earliest >= t - 1;
  const inWindow = at >= earliest && at <= t;
  return (
    <Dialog
      open
      onClose={close}
      busy={busy}
      title={`Restore ${cluster.name} to a moment`}
      footer={
        none || empty ? (
          <button autoFocus onClick={onClose} className={btn}>
            Close
          </button>
        ) : undefined
      }
    >
      {none || empty ? (
        <p className="text-[13px] text-muted">
          {none
            ? cluster.history_s === 0
              ? "This cluster keeps no history, so there's no earlier moment to go back to. Set a history window in Settings to keep one from now on."
              : "This node keeps no history (rolld --search-history 0), so there's no earlier moment to go back to."
            : `Its history starts at ${formatTime(earliest)}: there's no earlier moment to go back to yet.`}
        </p>
      ) : (
        <div className="space-y-4">
          <label className="block space-y-1">
            <span className="block text-[11px] text-subtle">Moment</span>
            <input
              type="datetime-local"
              step={1}
              value={toLocalInput(at)}
              min={toLocalInput(earliest)}
              max={toLocalInput(t)}
              onChange={(e) => {
                const v = fromLocalInput(e.target.value);
                if (v != null) setAt(v);
              }}
              className={`${input} w-full font-mono text-[12px]`}
            />
            <span className={`block text-[11px] ${inWindow ? "text-subtle" : "text-danger"}`}>
              {inWindow ? "Window" : "Pick a moment inside the window"}: <span className="font-mono">{formatTime(earliest)}</span> → now (
              {windowWords(cluster.history_window_s)} of history)
            </span>
          </label>
          <ul className="space-y-1.5 text-[13px] text-muted">
            <li>Its indices, data streams and their aliases go back to how they were at that moment.</li>
            <li>Its name, URL, password, users, API keys, roles, browser keys, templates, snapshot policies and settings stay as they are.</li>
            <li>
              What was written after it isn&apos;t lost: it&apos;s kept in an undo copy (a branch named{" "}
              <span className="font-mono text-[12px]">{cluster.name}-undo-…</span>) until the copy expires, so you can undo the restore.
            </li>
            <li>The cluster reloads: open scrolls and points in time close.</li>
          </ul>
          <Confirm
            word={cluster.name}
            action="Restore"
            busy={busy}
            onCancel={close}
            onConfirm={() => inWindow && onRestore(at)}
          >
            Restore <span className="text-fg">{cluster.name}</span> to <span className="font-mono text-fg">{formatTime(at)}</span>?
          </Confirm>
        </div>
      )}
    </Dialog>
  );
}

/** What the last reset did, with the way back. */
function RestoredNote({
  cluster,
  restored,
  busy,
  onUndo,
  onDone,
}: {
  cluster: SearchCluster;
  restored: Restored;
  busy: string | null;
  onUndo: (undo: UndoCopy) => void;
  onDone: () => void;
}) {
  const [undoing, setUndoing] = useState(false);
  const undo = restored.kind === "pending" ? null : restored.undo;
  const copy = undo && (
    <Link href={`/dashboard/search/${undo.id}`} className="font-mono text-[12px] text-accent hover:underline">
      {undo.name}
    </Link>
  );
  const title =
    restored.kind === "applied" ? `Restored to ${formatTime(restored.at)}` : restored.kind === "pending" ? "Restore recorded" : "Restore undone";
  return (
    <Panel
      title={
        <span className="flex items-center gap-2">
          <History className="size-4 text-muted" strokeWidth={1.5} /> {title}
        </span>
      }
      aside={
        <button onClick={onDone} className={btn}>
          Dismiss
        </button>
      }
      className="rise mt-6"
    >
      <div className="space-y-3 px-5 py-4 text-[13px] text-muted">
        {restored.kind === "pending" && (
          <p>
            {cluster.name} goes back to <span className="font-mono">{formatTime(restored.at)}</span> the next time it loads. Don&apos;t send the
            restore again.
          </p>
        )}
        {restored.kind === "applied" && (
          <p>
            {cluster.name}&apos;s indices and data streams are back as they were then; its credentials and settings didn&apos;t change.{" "}
            {undo ? (
              <>
                What was written after that is in {copy}
                {undo.expires_at != null && (
                  <>
                    {" "}
                    until <span className="font-mono">{formatTime(undo.expires_at)}</span>
                  </>
                )}
                .
              </>
            ) : (
              "No undo copy could be kept, so this can't be undone here."
            )}
          </p>
        )}
        {restored.kind === "undone" && (
          <p>
            {cluster.name} is back to the data in {copy}. The copy stays until it expires; keep it or delete it from its page.
          </p>
        )}
        {restored.kind === "applied" &&
          undo &&
          (undoing ? (
            <Confirm
              word={cluster.name}
              action="Undo restore"
              busy={busy === "undo"}
              onCancel={() => setUndoing(false)}
              onConfirm={() => onUndo(undo)}
            >
              Put {cluster.name} back to the data in <span className="font-mono text-fg">{undo.name}</span>. Anything written to{" "}
              {cluster.name} since the restore goes.
            </Confirm>
          ) : (
            <button onClick={() => setUndoing(true)} disabled={busy !== null} className={btn}>
              <Undo2 className="size-3.5" strokeWidth={1.5} /> Undo
            </button>
          ))}
      </div>
    </Panel>
  );
}

// --- Usage ---------------------------------------------------------------------------------------

/** A row of the cost estimate: a price (`v`), or a figure roll doesn't price (`shown`). */
type CostRow = { label: string; detail: string; v?: number; shown?: string };

function UsageTab({ cluster, info, busy, run }: { cluster: SearchCluster; info: SearchInfo; busy: string | null; run: Run }) {
  const [days, setDays] = useState(30);
  const [usage, setUsage] = useState<SearchUsage | null>(null);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    const load = () =>
      searchApi.usage(cluster.id, days).then(
        (u) => {
          if (!alive) return;
          setUsage(u);
          setErr(null);
        },
        (e) => alive && setErr(e instanceof Error ? e.message : String(e)),
      );
    load();
    const t = setInterval(load, POLL_MS * 4);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [cluster.id, days]);

  const u = usage?.days === days ? usage : null;
  const c = u?.cost;
  const p = info.pricing;
  const others = c ? [c.elastic_cloud_usd, c.elastic_serverless_usd, c.opensearch_service_usd, c.opensearch_serverless_usd].filter((v): v is number => v != null) : [];
  const cheapest = others.length ? Math.min(...others) : 0;
  const savings = c && cheapest > 0 ? 1 - c.total_usd / cheapest : null;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-[13px] text-muted">
          Metered every minute while loaded, including the time background jobs (watches, transforms, ILM, rollups) keep it
          awake; storage accrues while asleep too.
        </p>
        <div className="w-48">
          <Segmented
            value={days}
            options={[
              { label: "24h", value: 1 },
              { label: "7d", value: 7 },
              { label: "30d", value: 30 },
            ]}
            onChange={setDays}
          />
        </div>
      </div>
      {err && <p className="text-[13px] text-danger">{err}</p>}
      <SpendCap cluster={cluster} monthUsd={usage?.month_usd ?? null} busy={busy} run={run} />
      <Stats
        items={[
          {
            label: "Loaded",
            value: u ? `${(u.loaded_seconds / 3600).toFixed(1)} h` : "—",
            hint: u && u.hours > 0 ? `${Math.min(100, (u.loaded_seconds / (u.hours * 3600)) * 100).toFixed(1)}% of the time` : undefined,
          },
          { label: "Memory", value: u ? `${u.loaded_gib_hours.toFixed(3)} GiB-h` : "—", hint: u ? `peak ${formatBytes(u.peak_loaded_bytes)}` : undefined },
          { label: "Requests", value: u ? formatCount(u.requests) : "—", hint: u ? `${u.request_cpu_seconds.toFixed(1)} CPU-s on the node` : "every request the cluster served" },
          { label: "Storage", value: u ? `${u.stored_gib_months.toFixed(4)} GiB-mo` : "—", hint: u ? [`${formatBytes(u.stored_bytes)} now`, keptNote(cluster.kept_bytes)].filter(Boolean).join(" · ") : undefined },
        ]}
      />
      <div className="grid gap-4 lg:grid-cols-5">
        <Panel
          title="AWS cost estimate"
          aside={<span className="font-mono text-[11px] text-subtle">last {days === 1 ? "24 hours" : `${days} days`}</span>}
          className="lg:col-span-3"
        >
          <div className="px-5 py-4">
            {c ? (
              <table className="w-full text-[13px]">
                <tbody>
                  {[
                    { label: "Memory", detail: `${p.usd_per_gib_hour} USD / GiB-hour loaded`, v: c.memory_usd } as CostRow,
                    {
                      label: "Request CPU",
                      detail: `${(u?.request_cpu_seconds ?? 0).toFixed(1)} CPU-s its searches, writes and queries took, at ${p.usd_per_vcpu_hour} USD / vCPU-hour`,
                      v: c.request_cpu_usd,
                    },
                    { label: "Requests", detail: `${p.usd_per_million_requests.toPrecision(2)} USD / million for what each costs outside the measurement (TLS, HTTP, admission)`, v: c.requests_usd },
                    {
                      label: "Inference",
                      detail: `${(u?.inference_cpu_seconds ?? 0).toFixed(1)} CPU-s of the built-in model at ${p.usd_per_vcpu_hour} USD / vCPU-hour`,
                      v: c.inference_usd,
                    },
                    {
                      label: "Model tokens",
                      detail: `${formatCount(u?.input_tokens ?? 0)} in, ${formatCount(u?.output_tokens ?? 0)} out, for chat and completions; your provider bills them`,
                      shown: formatCount((u?.input_tokens ?? 0) + (u?.output_tokens ?? 0)),
                    },
                    { label: "Storage", detail: `S3 at ${p.usd_per_gb_month_s3} USD / GB-month`, v: c.storage_usd },
                  ].map((r: CostRow) => (
                    <tr key={r.label} className="border-b border-line">
                      <td className="py-2.5 pr-3 align-top">
                        <p>{r.label}</p>
                        <p className="text-[11px] text-subtle">{r.detail}</p>
                      </td>
                      <td className="py-2.5 text-right align-top font-mono tabular-nums">{r.shown ?? formatUsd(r.v ?? 0)}</td>
                    </tr>
                  ))}
                  <tr>
                    <td className="pt-3 font-medium">Total</td>
                    <td className="pt-3 text-right font-mono font-semibold tabular-nums">{formatUsd(c.total_usd)}</td>
                  </tr>
                </tbody>
              </table>
            ) : (
              <div className="text-[13px] text-subtle"><Connecting shape="lines" rows={2} label="Loading…" /></div>
            )}
          </div>
        </Panel>
        <Panel title="Same workload elsewhere" className="lg:col-span-2">
          <div className="space-y-4 px-5 py-4">
            <CompareBars
              rows={[
                { label: "roll (AWS cost estimate)", usd: c?.total_usd ?? 0, accent: true },
                { label: "Elastic Cloud Hosted (2 zones)", usd: c?.elastic_cloud_usd ?? 0 },
                ...(c?.elastic_serverless_usd != null ? [{ label: "Elastic Cloud Serverless (published on-demand example)", usd: c.elastic_serverless_usd }] : []),
                { label: "Amazon OpenSearch Service", usd: c?.opensearch_service_usd ?? 0 },
                { label: "OpenSearch Serverless (NextGen)", usd: c?.opensearch_serverless_usd ?? 0 },
              ]}
            />
            <p className="text-[13px]">
              {savings == null ? (
                <span className="text-subtle">—</span>
              ) : savings > 0 ? (
                <>
                  <span className="font-mono font-semibold">{savings > 0.99 ? ">99" : Math.round(savings * 100)}%</span>{" "}
                  <span className="text-muted">below the cheapest alternative&apos;s list price (roll&apos;s cost, not a price)</span>
                </>
              ) : (
                <span className="text-muted">About the same as the alternatives for this workload.</span>
              )}
            </p>
            <p className="text-[11px] text-subtle">
              List prices, us-east-1. Always on for the hours the cluster existed: Elastic Cloud Hosted from {p.elastic_cloud_usd_per_month} USD a
              month per {p.elastic_cloud_gb_per_block} GB in two zones (roll serves a cluster from one node); Elastic Cloud Serverless as its own
              example for this much data ({p.elastic_serverless_usd_per_vcu_hour[0]}–{p.elastic_serverless_usd_per_vcu_hour[1]} USD per VCU-hour,
              with search always provisioned); an m7g.medium.search domain at {p.opensearch_instance_usd_per_hour} USD an hour plus gp3 storage.
              OpenSearch Serverless NextGen scales to zero, so it&apos;s {p.opensearch_serverless_active_ocu} OCU ×{" "}
              {p.opensearch_serverless_usd_per_ocu_hour} USD an hour only while roll had the cluster loaded, plus hot storage at{" "}
              {p.opensearch_serverless_usd_per_gb_month} USD per GB-month.
            </p>
          </div>
        </Panel>
      </div>
    </div>
  );
}

/** The cluster's monthly spend cap: off by default; at the cap its endpoint answers 429. */
function SpendCap({ cluster, monthUsd, busy, run }: { cluster: SearchCluster; monthUsd: number | null; busy: string | null; run: Run }) {
  const saved = cluster.spend_cap_usd != null ? String(cluster.spend_cap_usd) : "";
  const [text, setText] = useState(saved);
  useEffect(() => setText(saved), [saved]);
  const cap = cluster.spend_cap_usd ?? null;
  const value = text.trim() === "" ? null : Number(text);
  const valid = value === null || (Number.isFinite(value) && value > 0);
  const capped = cluster.spend_capped_at != null;
  const share = cap && monthUsd != null ? Math.min(1, monthUsd / cap) : 0;
  return (
    <Panel
      title="Spend cap"
      aside={
        <span className={`text-[12px] ${capped ? "text-danger" : "text-subtle"}`}>
          {capped ? "reached: its endpoint answers 429" : cap ? `${formatUsd(monthUsd ?? 0)} of ${formatUsd(cap)} this month` : "off"}
        </span>
      }
    >
      <div className="space-y-3 px-5 py-4">
        <p className="max-w-[70ch] text-[13px] text-muted">
          The most this cluster&apos;s UTC month may cost. At the cap it takes no more searches or writes (clients and the console get a
          429 saying why) until the month ends or you raise or remove it; storage stays and keeps accruing, and this page and its
          settings keep working. Usage is checked every minute, so a month can pass the cap by about a minute&apos;s work.
        </p>
        {cap != null && (
          <div className="h-2 rounded-full bg-line" aria-hidden>
            <div
              className={`h-full rounded-full transition-[width] duration-300 motion-reduce:transition-none ${capped ? "bg-danger" : "bg-accent"}`}
              style={{ width: `${share * 100}%` }}
            />
          </div>
        )}
        <div className="flex flex-wrap items-center gap-2">
          <input
            value={text}
            onChange={(e) => setText(e.target.value)}
            inputMode="decimal"
            placeholder="no cap"
            aria-label="Monthly spend cap in US dollars"
            className={`${input} w-32 font-mono text-[12.5px]`}
          />
          <span className="text-[12px] text-subtle">USD a month</span>
          <button
            type="button"
            className={btn}
            disabled={busy !== null || !valid || text.trim() === saved}
            onClick={() => run("spend-cap", () => searchApi.update(cluster.id, { spend_cap_usd: value }))}
          >
            {busy === "spend-cap" ? <span className="shimmer">Saving…</span> : value === null && cap != null ? "Remove cap" : "Save"}
          </button>
        </div>
        {!valid && <p className="text-[12px] text-danger">A number of US dollars above 0, or empty for no cap.</p>}
        <p className="text-[12px] text-subtle">
          Rules on <span className="font-mono">spend_cap_pct</span> warn you at 50, 80 and 100% of it, e.g.{" "}
          <span className="font-mono">roll search alerts create {cluster.name} --metric spend_cap_pct --op &apos;&gt;=&apos; --threshold 80 …</span>;
          the Performance tab shows them.
        </p>
      </div>
    </Panel>
  );
}

function CompareBars({ rows }: { rows: { label: string; usd: number; accent?: boolean }[] }) {
  const max = Math.max(...rows.map((r) => r.usd), 1e-9);
  return (
    <div className="space-y-3">
      {rows.map((r) => (
        <div key={r.label} title={`${r.label}: $${r.usd.toPrecision(3)}`}>
          <div className="flex items-baseline justify-between text-[12px]">
            <span className="text-muted">{r.label}</span>
            <span className="font-mono tabular-nums">{formatUsd(r.usd)}</span>
          </div>
          <div className="mt-1.5 h-2 rounded-full bg-line">
            <div
              className={`h-full rounded-full transition-[width] duration-300 motion-reduce:transition-none ${r.accent ? "bg-accent" : "bg-fg/30"}`}
              style={{ width: `${r.usd > 0 ? Math.max(1.5, (r.usd / max) * 100) : 0}%` }}
            />
          </div>
        </div>
      ))}
    </div>
  );
}

// --- Settings, credentials, danger zone ----------------------------------------------------------

/** How far back the cluster can be reset or branched (`history_s`; null: the node's default). */
function HistorySetting({ cluster, info, busy, run }: { cluster: SearchCluster; info: SearchInfo; busy: string | null; run: Run }) {
  const saved = cluster.history_s;
  const [draft, setDraft] = useState<number | null>(saved);
  useEffect(() => setDraft(saved), [saved]);
  const kept = keptNote(cluster.kept_bytes);
  return (
    <Panel title="History" aside={<span className="text-[12px] text-subtle">{windowWords(cluster.history_window_s)} in effect</span>}>
      <div className="space-y-3 px-5 py-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <p className="max-w-[60ch] text-[13px] text-muted">
            How far back it can be restored to a moment or branched. What was overwritten or deleted inside the window is kept, billed as
            storage. Stored: <span className="font-mono">{formatBytes(cluster.stored_bytes)}</span>
            {kept && `; ${kept}`}.
          </p>
          <div className="flex items-center gap-2">
            <select
              aria-label="History window"
              value={draft ?? "default"}
              onChange={(e) => setDraft(e.target.value === "default" ? null : Number(e.target.value))}
              className={`${input} text-[12px]`}
            >
              <option value="default">Node default ({windowWords(info.history_retention_s)})</option>
              {historyChoices(info.history_max_s, saved).map((s) => (
                <option key={s} value={s}>
                  {s === 0 ? "None" : windowWords(s)}
                </option>
              ))}
            </select>
            <button
              type="button"
              className={btn}
              disabled={busy !== null || draft === saved}
              onClick={() => run("history", () => searchApi.update(cluster.id, { history_s: draft }))}
            >
              {busy === "history" ? <span className="shimmer">Saving…</span> : "Save"}
            </button>
          </div>
        </div>
        {draft === 0 && <p className="text-[12px] text-subtle">With none, it can&apos;t be restored to a moment or branched from the past.</p>}
      </div>
    </Panel>
  );
}

/** The cluster's IP allowlist, one network a line (as roll apps' allowed networks are edited). */
function AllowedNetworks({ cluster, busy, run }: { cluster: SearchCluster; busy: string | null; run: Run }) {
  const saved = (cluster.ip_allowlist ?? []).map((r) => (r.description ? `${r.cidr} ${r.description}` : r.cidr)).join("\n");
  const [text, setText] = useState(saved);
  useEffect(() => setText(saved), [saved]);
  const n = cluster.ip_allowlist?.length ?? 0;
  return (
    <Panel title="Network access" aside={<span className="text-[12px] text-subtle">checked before credentials</span>}>
      <div className="space-y-3 px-5 py-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <p className="max-w-[60ch] text-[13px] text-muted">
            {n
              ? `Only ${n === 1 ? "this network reaches" : `these ${n} networks reach`} the cluster's endpoint; everyone else gets a 403, whatever their credentials. This dashboard, the console and roll's API aren't filtered.`
              : "Any address with valid credentials reaches the cluster's endpoint. List networks to let only them in; this dashboard, the console and roll's API aren't filtered."}
          </p>
          <button
            type="button"
            className={btn}
            disabled={busy !== null || text === saved}
            onClick={() => run("allow", () => searchApi.update(cluster.id, { ip_allowlist: parseAllowList(text) }))}
          >
            {busy === "allow" ? <span className="shimmer">Saving…</span> : "Save"}
          </button>
        </div>
        <textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          rows={Math.min(8, Math.max(2, text.split("\n").length))}
          placeholder={"203.0.113.0/24 office\n2001:db8::/32"}
          spellCheck={false}
          aria-label="Allowed networks, one per line"
          className={`${input} w-full font-mono text-[12.5px]`}
        />
        <p className="text-[12px] text-subtle">
          A CIDR or an address a line, then an optional description; at most 64. Apps and previews hosted by roll connect from roll&apos;s
          own addresses: list those too if they use this cluster.
        </p>
      </div>
    </Panel>
  );
}

function SettingsTab({
  cluster,
  info,
  busy,
  run,
  onRotated,
  retentionS,
  onDeleted,
}: {
  cluster: SearchCluster;
  info: SearchInfo;
  busy: string | null;
  run: Run;
  onRotated: (c: SearchCluster) => void;
  /** How long it can be restored after the delete (0: not at all). */
  retentionS: number;
  onDeleted: () => void;
}) {
  const saved = settingsOf(cluster);
  const [draft, setDraft] = useState<SearchSettings>(saved);
  const [rotating, setRotating] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const changed = (Object.keys(saved) as (keyof SearchSettings)[]).filter((k) => draft[k] !== saved[k]);
  const reload = changed.includes("flavor") || changed.includes("destructive_requires_name");

  return (
    <div className="space-y-4">
      <Panel title="Settings" aside={<span className="text-[12px] text-subtle">limits apply live</span>}>
        <form
          className="space-y-5 px-5 py-4"
          onSubmit={(e) => {
            e.preventDefault();
            const patch: Partial<SearchSettings> = {};
            for (const k of changed) Object.assign(patch, { [k]: draft[k] });
            run("settings", () => searchApi.update(cluster.id, patch));
          }}
        >
          <SettingsFields value={draft} onChange={setDraft} />
          <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line pt-4">
            <span className="text-[12px] text-subtle">
              {changed.length
                ? `${changed.length} unsaved change${changed.length === 1 ? "" : "s"}${reload ? " — the cluster reloads (it sleeps now and wakes on the next request)" : ""}`
                : "Up to date"}
            </span>
            <div className="flex gap-2">
              {changed.length > 0 && (
                <button type="button" onClick={() => setDraft(saved)} className={btn}>
                  Reset
                </button>
              )}
              <button type="submit" disabled={busy !== null || !changed.length} className={primary}>
                {busy === "settings" ? <span className="shimmer">Applying…</span> : "Save"}
              </button>
            </div>
          </div>
        </form>
      </Panel>

      <HistorySetting cluster={cluster} info={info} busy={busy} run={run} />

      <AllowedNetworks cluster={cluster} busy={busy} run={run} />

      <div id="browser-search" className="scroll-mt-16">
        <BrowserSearch cluster={cluster} busy={busy} run={run} />
      </div>

      <div id="api-keys" className="scroll-mt-16">
        <ApiKeys cluster={cluster} />
      </div>

      <Remotes cluster={cluster} />

      <AuditLog cluster={cluster} />

      <div className="grid gap-4 lg:grid-cols-2">
        <Panel title="Password">
          <div className="space-y-3 px-5 py-4">
            <p className="text-[13px] text-muted">
              Rotate the password. Requests with the old one fail from the next request on; the new one is shown once.
            </p>
            {rotating ? (
              <div className="flex gap-2">
                <button
                  disabled={busy !== null}
                  onClick={async () => {
                    const r = await run("rotate", () => searchApi.rotatePassword(cluster.id));
                    setRotating(false);
                    if (r) onRotated(r);
                  }}
                  className={primary}
                >
                  {busy === "rotate" ? <span className="shimmer">Rotating…</span> : "Rotate now"}
                </button>
                <button onClick={() => setRotating(false)} className={btn}>
                  Cancel
                </button>
              </div>
            ) : (
              <button onClick={() => setRotating(true)} className={btn}>
                <KeyRound className="size-3.5" /> Rotate password
              </button>
            )}
          </div>
        </Panel>

        <Panel title="Delete cluster">
          <div className="space-y-3 px-5 py-4">
            <p className="text-[13px] text-muted">
              Removes the cluster: it stops answering at once and its name is free.{" "}
              {retentionS > 0
                ? `Its indices are kept for ${formatWindow(retentionS)} (billed as storage), so it can be restored from the Search page; then they go for good.`
                : "Its indices and history go with it."}{" "}
              Branches keep working: segments they share stay until nothing uses them.
            </p>
            {deleting ? (
              <Confirm
                word={cluster.name}
                action="Delete cluster"
                busy={busy === "delete"}
                onCancel={() => setDeleting(false)}
                onConfirm={async () => {
                  const r = await run("delete", () => searchApi.remove(cluster.id));
                  if (r) onDeleted();
                }}
              >
                {retentionS > 0 ? `It can be restored for ${formatWindow(retentionS)}.` : "This can't be undone."}
              </Confirm>
            ) : (
              <button onClick={() => setDeleting(true)} className={`${btn} hover:border-danger/50 hover:text-danger`}>
                <Trash2 className="size-3.5" /> Delete {cluster.name}
              </button>
            )}
          </div>
        </Panel>
      </div>
    </div>
  );
}
