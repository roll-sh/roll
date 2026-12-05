import type { LinkKind } from "./apps-api";
import type { ResourceView } from "./workspace-resources";

/**
 * The canvas resources a service can link to, by the link kind roll apps takes for each. A module
 * of its own so the project page (every card's "+") doesn't load the variables editor for it.
 */
export const LINKABLE: Partial<Record<ResourceView["kind"], LinkKind>> = { postgres: "postgres", redis: "redis", bucket: "bucket", stream: "stream", nosql: "nosql", search: "search", queue: "queue", tasks: "tasks", service: "service" };
