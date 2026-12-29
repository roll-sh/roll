/** Making something in its product. Its own file, as nobody needs it before they press Deploy: the store loads it then. */

import { holdsPassword } from "./new-password";
import { nosqlDatabasesApi } from "./nosql-databases";
import { qapi } from "./queues-api";
import { redisDatabasesApi } from "./redis-databases";
import { api, streams } from "./roll-api";
import { clustersApi } from "./search-clusters";
import { makeDatabase } from "./serverless-api";
import { bucketsApi } from "./storage-buckets";
import { tasksServersApi } from "./tasks-servers";
import { type Like, outsideWhy } from "./workspace-resources";
import type { ResourceKind } from "./workspace-api";

/** Creates the resource in its product: its ref, and why it isn't in the project where rolld says so. `projectId`: the
 * project it's made in, which every product is told: a member's role there decides, and its people get in. */
export async function createResource(kind: ResourceKind, name: string, projectId?: string, { pg_version, queue_type, backups, ...nosql }: Like = {}): Promise<{ ref: string; outside?: string }> {
  const is = (ref: string, answer: object) => ({ ref, outside: outsideWhy(answer) });
  const id = <T extends { id: string }>(made: T) => is(made.id, made);
  switch (kind) {
    case "postgres":
      return id(await api.createProject(name, pg_version, projectId));
    case "redis":
      return id(await redisDatabasesApi.create(name, {}, projectId));
    case "sqlite":
    case "mysql":
      return id(await makeDatabase(kind, name, projectId));
    case "stream":
      return id(await streams.create(name, projectId));
    case "bucket": {
      const made = await bucketsApi.createBucket(name, {}, projectId);
      return is(made.name, made);
    }
    case "nosql":
      return id(await nosqlDatabasesApi.create({ name, ...nosql }, projectId));
    case "search": {
      const hold = holdsPassword();
      const made = await clustersApi.create(name, backups === false ? { backups } : {}, projectId);
      hold(made.id, made.password);
      return id(made);
    }
    case "queue": {
      const made = await qapi.createVhost({ name, default_queue_type: queue_type }, projectId);
      return is(made.ref ?? made.name, made);
    }
    case "tasks":
      return id(await tasksServersApi.create(name, projectId));
    case "repo":
      throw new Error("A repository is added with its own sheet: Add, then Repository.");
    case "service":
      throw new Error("A service needs a source: make it with New service.");
    case "mcp_upstream":
      throw new Error("An MCP server is registered with its own form: Add, then MCP server.");
    case "ci":
      throw new Error("CI is set up with its own popup: Add, then CI.");
  }
}
