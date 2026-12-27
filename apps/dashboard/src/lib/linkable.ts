import { appsApi, type LinkKind, type Region, type Service } from "./apps-api";
import { useKnown } from "./known";
import type { ResourceView } from "./workspace-resources";

/**
 * The canvas resources a service can link to, by the link kind roll apps takes for each. A module
 * of its own so the project page (every card's "+") doesn't load the variables editor for it.
 */
export const LINKABLE: Partial<Record<ResourceView["kind"], LinkKind>> = { postgres: "postgres", redis: "redis", bucket: "bucket", stream: "stream", nosql: "nosql", search: "search", queue: "queue", tasks: "tasks", service: "service", sqlite: "sqlite", mysql: "mysql" };

/** What an app may do with a bucket's files. */
export type FileAccess = "read" | "write";
/**
 * Whether an app's link to a bucket can be one that only reads: each service says so (`link_access`), and where
 * there's none yet the server's regions do (`useAccessKnown`). A server from
 * before doesn't, and every key it makes writes, so nothing is offered or promised there.
 */
export const accessKnown = (says: readonly { link_access?: readonly string[] }[] | null | undefined) => !!says?.some((s) => s.link_access?.includes("bucket"));
/** {@link accessKnown} of a project's apps. One without any asks the server itself, so its first app is asked about too. */
export function useAccessKnown(services: readonly Service[] | null | undefined) {
  const none = services?.length === 0;
  const { value } = useKnown<Region[]>(none ? "/v1/apps/regions" : null, { read: appsApi.regions });
  return accessKnown(none ? value : services);
}
/**
 * The right on a thing that giving it to an app takes. An app's key that writes and deletes in a bucket is its admins'
 * to hand out. One that reads, and the rest, take seeing what signs in. `known`: {@link accessKnown}.
 */
export const lendTakes = (kind: string, known = false): "admin" | "reveal" => (kind === "bucket" && !known ? "admin" : "reveal");
/** What an app can do with a bucket it's connected to. Without `access` the server is one from before, where it's everything. */
export const filesSaid = (app: string, bucket: string, access?: FileAccess) => (access ? `${app} can ${access === "read" ? "read" : "read, add and delete"} files in ${bucket}.` : `${app} can read, write and delete files in ${bucket}.`);
