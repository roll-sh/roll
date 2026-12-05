import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { esJson, type SearchCluster } from "@/lib/search-api";

export const TABS = ["overview", "indices", "discover", "console", "playground", "analyze", "relevance", "inference", "pipelines", "alerts", "snapshots", "connectors", "branches", "performance", "usage", "settings"] as const;
export type Tab = (typeof TABS)[number];

/** What a cluster is for, as far as the page can tell from what it holds. */
export type ClusterUse = "search" | "logs" | "site" | "app";

type Group = "overview" | "data" | "search" | "logs" | "operate";

const GROUP_LABEL: Record<Group, string> = { overview: "Overview", data: "Data", search: "Search", logs: "Logs", operate: "Operate" };

/** The tabs by job: what's in the cluster and how it gets there, tuning what a search finds,
 * reading logs, and running the cluster. */
const GROUP_TABS: Record<Group, readonly Tab[]> = {
  overview: ["overview"],
  data: ["indices", "connectors", "pipelines", "snapshots", "branches"],
  search: ["playground", "relevance", "inference", "analyze"],
  logs: ["discover", "alerts"],
  operate: ["performance", "console", "usage", "settings"],
};

/** The groups in the order a cluster's use reads them, and the tab each opens on first. */
const BY_USE: Record<ClusterUse, { groups: Group[]; first: Partial<Record<Group, Tab>> }> = {
  search: { groups: ["overview", "data", "search", "logs", "operate"], first: {} },
  logs: { groups: ["overview", "logs", "data", "search", "operate"], first: {} },
  site: { groups: ["overview", "data", "search", "logs", "operate"], first: { data: "connectors" } },
  app: { groups: ["overview", "search", "data", "logs", "operate"], first: { search: "relevance" } },
};

export const groupOf = (t: Tab): Group => (Object.keys(GROUP_TABS) as Group[]).find((g) => GROUP_TABS[g].includes(t))!;

/** The tab a hash opens (`#discover?view=…`: a tab's own state may follow its name). */
export function tabFromHash(hash: string): Tab | null {
  const h = hash.replace(/^#/, "").split("?")[0] as Tab;
  return TABS.includes(h) ? h : null;
}

/** The open tab, from the URL's hash on load, on a move to another cluster and on a hash typed
 * in; choosing one writes it back (Overview: no hash). */
export function useClusterTab(id: string): [Tab, (t: Tab) => void] {
  const [tab, setTabRaw] = useState<Tab>("overview");
  useEffect(() => {
    const read = () => setTabRaw(tabFromHash(window.location.hash) ?? "overview");
    read();
    window.addEventListener("hashchange", read);
    return () => window.removeEventListener("hashchange", read);
  }, [id]);
  const setTab = (t: Tab) => {
    setTabRaw(t);
    window.history.replaceState(null, "", t === "overview" ? window.location.pathname : `#${t}`);
  };
  return [tab, setTab];
}

const CRAWLERS = ["roll_web_crawler", "elastic-crawler"];

/** What the cluster is for: a crawler connector makes it site search, a search application an
 * app's search, a `logs-*` data stream a logs cluster. Asked only of a loaded cluster (it never
 * wakes one to sort tabs) and remembered per cluster in this browser. The order shown stays put
 * for the visit: what the cluster says orders the groups from the next visit on, so the groups
 * never move under a pointer about to click one. */
export function useClusterUse(cluster: SearchCluster | null): ClusterUse {
  const [use, setUse] = useState<ClusterUse>("search");
  const loaded = cluster?.status.state === "loaded";
  const id = cluster?.id;
  const flavor = cluster?.flavor;
  // The order this visit shows: what was remembered when the cluster opened, or the default.
  useEffect(() => {
    if (!id) return;
    let kept: string | null = null;
    try {
      kept = localStorage.getItem(`roll.search.use.${id}`);
    } catch {
      // No storage (a private window): the default order.
    }
    setUse(kept && kept in BY_USE ? (kept as ClusterUse) : "search");
  }, [id]);
  // What the cluster says it's for, kept for the next visit.
  useEffect(() => {
    if (!id || !loaded) return;
    void Promise.all([
      esJson<{ data_streams?: { name: string }[] }>(id, "GET", "/_data_stream/logs-*").catch(() => null),
      esJson<{ results?: { service_type?: string | null }[] }>(id, "GET", "/_connector?size=100").catch(() => null),
      flavor === "opensearch" ? null : esJson<{ count?: number }>(id, "GET", "/_application/search_application?size=1").catch(() => null),
    ]).then(([streams, connectors, apps]) => {
      if (!streams && !connectors && !apps) return;
      const found: ClusterUse = connectors?.results?.some((c) => CRAWLERS.includes(c.service_type ?? ""))
        ? "site"
        : (apps?.count ?? 0) > 0
          ? "app"
          : (streams?.data_streams?.length ?? 0) > 0
            ? "logs"
            : "search";
      try {
        localStorage.setItem(`roll.search.use.${id}`, found);
      } catch {
        // As above.
      }
    });
  }, [id, flavor, loaded]);
  return use;
}

/** Arrow keys move along a row (wrapping, Home and End too); Down goes from a group to its open
 * tab and Up back. Tab moves through both rows as usual. */
function onRowKey(e: KeyboardEvent<HTMLElement>, other: () => HTMLElement | null | undefined) {
  const items = [...e.currentTarget.querySelectorAll<HTMLButtonElement>("button")];
  const at = items.indexOf(document.activeElement as HTMLButtonElement);
  const to = (i: number) => {
    e.preventDefault();
    items[(i + items.length) % items.length]?.focus();
  };
  if (e.key === "ArrowRight") to(at + 1);
  else if (e.key === "ArrowLeft") to(at - 1);
  else if (e.key === "Home") to(0);
  else if (e.key === "End") to(items.length - 1);
  else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    const el = other();
    if (el) {
      e.preventDefault();
      el.focus();
    }
  }
}

/** The cluster's sections: the groups in a row, the open group's tabs under it. Every tab is
 * one or two clicks away on every cluster; the cluster's use only orders them. */
export function ClusterNav({ cluster, tab, use, onTab }: { cluster: SearchCluster; tab: Tab; use: ClusterUse; onTab: (t: Tab) => void }) {
  const { groups, first } = BY_USE[use];
  const has = (t: Tab) => t !== "alerts" || cluster.flavor !== "opensearch";
  const tabsOf = (g: Group) => {
    const all = GROUP_TABS[g].filter(has);
    const lead = first[g];
    return lead ? [lead, ...all.filter((t) => t !== lead)] : all;
  };
  const open = groupOf(tab);
  // The tab each group was last left on, so a group opens where the reader was.
  const last = useRef<Partial<Record<Group, Tab>>>({});
  last.current[open] = tab;
  const groupRow = useRef<HTMLDivElement>(null);
  const tabRow = useRef<HTMLDivElement>(null);
  const inner = tabsOf(open);
  return (
    <nav className="mt-6" aria-label="Cluster sections">
      {/* overflow-x-auto turns overflow-y to auto too: a tab overlapping the hairline (-mb-px)
          would make the bar scroll by a pixel and show a scrollbar on classic-scrollbar systems. */}
      <div
        ref={groupRow}
        className="flex gap-1 overflow-x-auto scroll-fade-x overflow-y-hidden border-b border-line [scrollbar-width:none]"
        onKeyDown={(e) => onRowKey(e, () => tabRow.current?.querySelector<HTMLElement>("[aria-current=page]"))}
      >
        {groups.map((g) => {
          const on = g === open;
          return (
            <button
              key={g}
              type="button"
              onClick={() => onTab(last.current[g] ?? tabsOf(g)[0])}
              aria-current={on ? "true" : undefined}
              title={g === "overview" ? undefined : tabsOf(g).map((t) => t[0].toUpperCase() + t.slice(1)).join(", ")}
              className={`shrink-0 border-b px-2.5 py-2 text-[13px] transition-colors duration-150 ${on ? "border-fg text-fg" : "border-transparent text-muted hover:text-fg"}`}
            >
              {GROUP_LABEL[g]}
            </button>
          );
        })}
      </div>
      {open !== "overview" && (
        <div
          ref={tabRow}
          role="group"
          aria-label={GROUP_LABEL[open]}
          className="mt-3 flex flex-wrap gap-1"
          onKeyDown={(e) => onRowKey(e, () => groupRow.current?.querySelector<HTMLElement>("[aria-current=true]"))}
        >
          {inner.map((t) => (
            <button
              key={t}
              type="button"
              onClick={() => onTab(t)}
              aria-current={t === tab ? "page" : undefined}
              className={`rounded-md px-2.5 py-1 text-[13px] capitalize transition-colors duration-150 ${t === tab ? "bg-fg/[0.06] text-fg" : "text-muted hover:text-fg"}`}
            >
              {t}
              {t === "branches" && cluster.branches.length > 0 && <span className="ml-1.5 font-mono text-[11px] text-subtle">{cluster.branches.length}</span>}
            </button>
          ))}
        </div>
      )}
    </nav>
  );
}
