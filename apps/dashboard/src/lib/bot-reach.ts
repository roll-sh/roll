import type { BotPlatform } from "./bots-api";

/** What a bot may use of roll (docs/code/bots.md §5.14), in the profile's words. */

/** What a product is called in a list of them ("Redis, Postgres and services"). */
const PRODUCT: Record<string, string> = {
  apps: "Services",
  postgres: "Postgres",
  redis: "Redis",
  sqlite: "SQLite",
  mysql: "MySQL",
  storage: "Storage",
  streams: "Streams",
  nosql: "NoSQL",
  queues: "Queues",
  tasks: "Tasks",
  search: "Search",
  secrets: "Secrets",
  workspace: "Projects",
  previews: "Previews",
  observability: "Logs and metrics",
};

export const productWord = (p: string) => PRODUCT[p] ?? p;

/** The settings group's line: what its turns reach, or why nothing. */
export function platformLine(p: BotPlatform, projectName: (id: string) => string): string {
  if (!p.available.length) return "Not on this roll";
  if (!p.enabled) return "Only its repos";
  const what = p.products === null ? "Everything you can reach" : p.products.length ? listWords(p.products.map(productWord)) : "Nothing";
  if (p.projects === null) return what;
  const where = p.projects.length === 1 ? projectName(p.projects[0]) : `${p.projects.length} projects`;
  return `${what} · ${where}`;
}

function listWords(xs: string[]): string {
  if (xs.length <= 2) return xs.join(" and ");
  if (xs.length > 3) return `${xs.slice(0, 2).join(", ")} and ${xs.length - 2} more`;
  return `${xs.slice(0, -1).join(", ")} and ${xs.at(-1)}`;
}
