import type { ReactNode } from "react";
import { AgentsArt, AppsArt, CodeArt, PreviewsArt } from "./build";
import { NosqlArt, PostgresArt, RedisArt, SearchArt, StorageArt } from "./data";
import { QueuesArt, StreamsArt, TasksArt } from "./messaging";
import { AccessArt, GatewayArt, SecretsArt } from "./platform";

/** Each product's drawing. */
export const ART: Record<string, () => ReactNode> = {
  postgres: PostgresArt,
  redis: RedisArt,
  nosql: NosqlArt,
  search: SearchArt,
  storage: StorageArt,
  streams: StreamsArt,
  queues: QueuesArt,
  tasks: TasksArt,
  apps: AppsArt,
  previews: PreviewsArt,
  code: CodeArt,
  agents: AgentsArt,
  secrets: SecretsArt,
  access: AccessArt,
  gateway: GatewayArt,
};
