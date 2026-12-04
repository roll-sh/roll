import { Telescope } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { appsApi, type LogDrain } from "@/lib/apps-api";
import { appLogsHref } from "@/lib/search-discover";
import { resourceKey } from "@/lib/workspace-resources";
import { useWorkspace } from "@/lib/workspace-store";
import { btn } from "../ui";

/** What a search drain's `metrics_stream` says of its logs' stream (the same namespace). */
const logsStream = (d: LogDrain) => (d.metrics_stream?.startsWith("metrics-roll.apps.otel-") ? `logs-roll.apps-${d.metrics_stream.slice("metrics-roll.apps.otel-".length)}` : null);

/** A project's search drains that take this service's output in this environment. */
export function drainsFor(drains: LogDrain[], service: string, env: string): LogDrain[] {
  return drains.filter((d) => d.format === "search" && d.sources.includes("runtime") && (d.services.length === 0 || d.services.includes(service)) && (d.environments.length === 0 || d.environments.includes(env)));
}

const hostOf = (url: string | undefined) => {
  try {
    return url ? new URL(url).hostname : null;
  } catch {
    return null;
  }
};

/**
 * Where a service's drained logs are: the drains' one data stream (else every roll apps logs
 * stream), on the project's search cluster whose address has the drains' host. A drain's answer
 * doesn't name its cluster, and nothing is asked of a cluster to find out (a search would wake a
 * sleeping one): with no cluster of that host, or several (clusters sharing the node's address),
 * `cluster` is `null` and the link goes to the search page instead.
 */
export function logsTarget(drains: LogDrain[], clusters: { id: string; url?: string }[]): { cluster: string | null; stream: string } | null {
  if (drains.length === 0) return null;
  const streams = [...new Set(drains.map(logsStream))];
  const stream = streams.length === 1 && streams[0] ? streams[0] : "logs-roll.apps-*";
  const hosts = new Set(drains.map((d) => d.host));
  const matched = clusters.filter((c) => {
    const h = hostOf(c.url);
    return h !== null && hosts.has(h);
  });
  return { cluster: matched.length === 1 ? matched[0].id : null, stream };
}

/**
 * The Logs tab's way to roll search: when the project drains this service's output into a search
 * cluster (docs/apps/README.md, "Log drains"), a link that opens Discover there, on the drain's
 * data stream, filtered to the service, the environment and (when one is picked) the deployment,
 * in Live mode. When the cluster can't be told ([`logsTarget`]), the search page.
 */
export function SearchLogsLink({ project, service, env, deployment }: { project: string; service: string; env: string; deployment?: string }) {
  const ws = useWorkspace();
  const clusters = (ws.projects.find((p) => p.id === project)?.resources ?? []).filter((r) => r.kind === "search").map((r) => ({ id: r.ref, url: ws.inventory.get(resourceKey(r))?.connect }));
  const [drains, setDrains] = useState<LogDrain[] | null>(null);
  useEffect(() => {
    let live = true;
    setDrains(null);
    appsApi.drains(project).then(
      (d) => live && setDrains(drainsFor(d, service, env)),
      () => live && setDrains([]),
    );
    return () => {
      live = false;
    };
  }, [project, service, env]);
  const target = drains && clusters.length ? logsTarget(drains, clusters) : null;
  if (!target) return null;
  if (!target.cluster)
    return (
      <Link href="/dashboard/search" className={btn} title={`These logs are in ${target.stream} on one of the project's search clusters`}>
        <Telescope className="size-3.5" strokeWidth={1.5} /> Search
      </Link>
    );
  return (
    <Link href={appLogsHref({ cluster: target.cluster, stream: target.stream, service, environment: env, deployment })} className={btn} title={`These logs in roll search's Discover, live: ${target.stream}${deployment ? `, deployment ${deployment}` : ""}`}>
      <Telescope className="size-3.5" strokeWidth={1.5} /> Discover
    </Link>
  );
}
