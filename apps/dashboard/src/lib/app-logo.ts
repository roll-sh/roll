import type { Plan, Service } from "./apps-api";
import { mainEnvironment } from "./apps-services";
import type { Logo } from "./logos";

const templates: Partial<Record<string, Logo>> = { mysql: "mysql", mongodb: "mongodb", rabbitmq: "rabbitmq" };
/** By an image's own name, without its registry, its owner and its tag. */
const images: Partial<Record<string, Logo>> = {
  mysql: "mysql",
  mongo: "mongodb",
  rabbitmq: "rabbitmq",
  postgres: "postgres",
  redis: "redis",
  node: "node",
  golang: "go",
  python: "python",
  rust: "rust",
  n8n: "n8n",
  umami: "umami",
  "uptime-kuma": "uptime-kuma",
  directus: "directus",
  metabase: "metabase",
  "mattermost-team-edition": "mattermost",
  listmonk: "listmonk",
};
const frameworks: Partial<Record<string, Logo>> = { next: "nextjs", astro: "astro" };
const providers: Partial<Record<Plan["provider"], Logo>> = { node: "node", go: "go", python: "python", rust: "rust", dockerfile: "docker" };

type App = Pick<Service, "source" | "template"> & Partial<Pick<Service, "environments">>;
/** The logo of what an app is, where roll knows it: what its last build found (`plan`, else what the list of apps says of its main environment), or the image it runs. */
export function appLogo(service: App, plan?: Pick<Plan, "provider" | "framework"> | null): Logo | undefined {
  if (service.template) return templates[service.template];
  if (service.source.kind === "image") return images[service.source.image.split("/").pop()!.split(/[:@]/)[0]] ?? "docker";
  const made = plan ?? (service.environments && mainEnvironment({ environments: service.environments })?.plan);
  return made ? (frameworks[made.framework ?? ""] ?? providers[made.provider]) : undefined;
}
