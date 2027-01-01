import type { ToolSlug } from "../tools";
import type { Words } from "./type";

/** Each tool's words, loaded with its page. */
export const WORDS: Record<ToolSlug, () => Promise<{ words: Words }>> = {
  "mcp-config": () => import("./mcp-config"),
  "github-actions-cost": () => import("./github-actions-cost"),
  cron: () => import("./cron"),
  "env-checker": () => import("./env-checker"),
  "secret-generator": () => import("./secret-generator"),
  "jwt-decoder": () => import("./jwt-decoder"),
  "ai-crawlers": () => import("./ai-crawlers"),
  "llms-txt": () => import("./llms-txt"),
  dockerfile: () => import("./dockerfile"),
  "redis-memory": () => import("./redis-memory"),
};
