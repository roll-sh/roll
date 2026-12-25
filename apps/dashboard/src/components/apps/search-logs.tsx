import { type LogDrain } from "@/lib/apps-api";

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
 * goes to the project's canvas); drains into more than one stream read every roll apps logs stream.
 */
export function logsTarget(drains: LogDrain[], clusters: string[]): { cluster: string | null; stream: string } | null {
  if (drains.length === 0) return null;
  const cluster = theOne(drains.map((d) => d.cluster));
  return { cluster: cluster !== undefined && clusters.includes(cluster) ? cluster : null, stream: theOne(drains.map((d) => d.stream)) ?? "logs-roll.apps-*" };
}
