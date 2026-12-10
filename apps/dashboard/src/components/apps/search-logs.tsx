import { Telescope } from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { appsApi, type LogDrain } from "@/lib/apps-api";
import { appLogsHref } from "@/lib/search-discover";
import { useWorkspace } from "@/lib/workspace-store";
import { btn } from "../ui";

/** A project's search drains that take this service's output in this environment. */
export function drainsFor(drains: LogDrain[], service: string, env: string): LogDrain[] {
  return drains.filter((d) => d.format === "search" && d.sources.includes("runtime") && (d.services.length === 0 || d.services.includes(service)) && (d.environments.length === 0 || d.environments.includes(env)));
}

/** The one value every drain has, if they agree. */
const theOne = (xs: (string | undefined)[]) => {
  const set = new Set(xs);
  return set.size === 1 ? [...set][0] : undefined;
};

/**
 * Where a service's drained logs are: the roll search cluster and data stream its search drains
 * name (`cluster` and `stream`, docs/apps/http-api.md's `LogDrain`). Drains into more than one
 * cluster, or into one that's no longer on the project's canvas, give `cluster: null` (the link
 * goes to the search page); drains into more than one stream read every roll apps logs stream.
 */
export function logsTarget(drains: LogDrain[], clusters: string[]): { cluster: string | null; stream: string } | null {
  if (drains.length === 0) return null;
  const cluster = theOne(drains.map((d) => d.cluster));
  return { cluster: cluster !== undefined && clusters.includes(cluster) ? cluster : null, stream: theOne(drains.map((d) => d.stream)) ?? "logs-roll.apps-*" };
}

/**
 * The Logs tab's way to roll search: when the project drains this service's output into a search
 * cluster (docs/apps/README.md, "Log drains"), a link that opens Discover there, on the drain's
 * data stream, filtered to the service, the environment and (when one is picked) the deployment,
 * in Live mode. When the drains don't name one cluster on the canvas ([`logsTarget`]), the search page.
 */
export function SearchLogsLink({ project, service, env, deployment }: { project: string; service: string; env: string; deployment?: string }) {
  const ws = useWorkspace();
  const clusters = (ws.projects.find((p) => p.id === project)?.resources ?? []).filter((r) => r.kind === "search").map((r) => r.ref);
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
