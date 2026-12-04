import { Telescope } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { appsApi, type LogDrain } from "@/lib/apps-api";
import { esJson } from "@/lib/search-api";
import { appLogsHref } from "@/lib/search-discover";
import { useWorkspace } from "@/lib/workspace-store";
import { btn } from "../ui";

/** What a search drain's `metrics_stream` says of its logs' stream (the same namespace). */
const logsStream = (d: LogDrain) => (d.metrics_stream?.startsWith("metrics-roll.apps.otel-") ? `logs-roll.apps-${d.metrics_stream.slice("metrics-roll.apps.otel-".length)}` : null);

/** A project's search drains that take this service's output in this environment. */
export function drainsFor(drains: LogDrain[], service: string, env: string): LogDrain[] {
  return drains.filter((d) => d.format === "search" && d.sources.includes("runtime") && (d.services.length === 0 || d.services.includes(service)) && (d.environments.length === 0 || d.environments.includes(env)));
}

/**
 * The Logs tab's way to roll search: when the project drains this service's output into a search
 * cluster (docs/apps/README.md, "Log drains"), a link that opens Discover there, on the drain's
 * data stream, filtered to the service, the environment and (when one is picked) the deployment,
 * in Live mode. A drain's answer doesn't name its cluster, so it's the project's search cluster;
 * with several, the first that has this service's lines (one small search on each, with the
 * viewer's own read access). Nothing shows when there's no such drain or cluster.
 */
export function SearchLogsLink({ project, service, env, deployment }: { project: string; service: string; env: string; deployment?: string }) {
  const ws = useWorkspace();
  const clusters = (ws.projects.find((p) => p.id === project)?.resources ?? []).filter((r) => r.kind === "search").map((r) => r.ref);
  const key = clusters.join(",");
  const [target, setTarget] = useState<{ cluster: string; stream: string } | null>(null);
  useEffect(() => {
    let live = true;
    setTarget(null);
    const list = key ? key.split(",") : [];
    if (list.length === 0) return;
    void (async () => {
      const mine = drainsFor(await appsApi.drains(project), service, env);
      if (!mine.length || !live) return;
      const known = [...new Set(mine.map(logsStream))];
      const stream = known.length === 1 && known[0] ? known[0] : "logs-roll.apps-*";
      if (list.length === 1) return setTarget({ cluster: list[0], stream });
      for (const cluster of list) {
        const r = await esJson<{ hits?: { total?: { value: number } } }>(cluster, "POST", `/${encodeURIComponent(stream)}/_search`, { size: 0, terminate_after: 1, track_total_hits: true, query: { term: { "roll.service_id": service } } }).catch(() => null);
        if (!live) return;
        if ((r?.hits?.total?.value ?? 0) > 0) return setTarget({ cluster, stream });
      }
    })().catch(() => {});
    return () => {
      live = false;
    };
  }, [project, service, env, key]);
  if (!target) return null;
  return (
    <Link href={appLogsHref({ ...target, service, environment: env, deployment })} className={btn} title={`These logs in roll search's Discover, live: ${target.stream}${deployment ? `, deployment ${deployment}` : ""}`}>
      <Telescope className="size-3.5" strokeWidth={1.5} /> Discover
    </Link>
  );
}
