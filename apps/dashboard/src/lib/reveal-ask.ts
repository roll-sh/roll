/**
 * "Ask to reveal" on a refusal (docs/secrets.md, "Approved reveals"): a reveal a person makes in an
 * environment that asks for approved reveals answers 403 `reveal_approval_required`, and a
 * registration there 403 `lasting_approval_required` (with `lasting`, the registration, and its
 * `project`), from roll secrets or from a product that registers one (a search cluster's snapshot
 * repository, a code reviewer's key, an MCP gateway upstream). Every such call's refusal passes
 * through `noteRevealAsk`, which keeps the latest such ask, filled in from the request it refused;
 * the secrets page offers to open it.
 */

import { useSyncExternalStore } from "react";
import type { Lasting } from "@roll/secrets/types";

export interface RevealAsk {
  project: string;
  env: string;
  /** The folder the refused reveal read. */
  path: string;
  /** The key it read, when it read one. */
  keys?: string[];
  /** A lasting one's registration, as the refusal gave it. */
  lasting?: Lasting;
}

const PROJECT = /^\/v1\/secrets\/projects\/([^/?]+)/;
const ENVIRONMENT = /^\/v1\/secrets\/projects\/[^/?]+\/environments\/([^/?]+)(?:\/secrets\/([^/?]+))?/;

/**
 * The ask a refusal of `path` (with its query) answered `body` carries, if it's one. A lasting one
 * can come from any route, roll secrets' or another product's: its environment is the one the
 * refusal names, and its project the refusal's `project` (another product's path doesn't name
 * one), else the secrets route's, else `page`, the project the page is in.
 */
export function askOf(path: string, body: unknown, page?: string): RevealAsk | null {
  const b = body as { code?: unknown; lasting?: unknown; project?: unknown } | null;
  const dec = decodeURIComponent;
  const route = PROJECT.exec(path);
  const folder = new URLSearchParams(path.split("?")[1] ?? "").get("path") || "/";
  if (b?.code === "lasting_approval_required") {
    const lasting = b.lasting as Lasting | undefined;
    if (!lasting || typeof lasting !== "object" || typeof lasting.environment !== "string") return null;
    const project = typeof b.project === "string" && b.project ? b.project : route ? dec(route[1]) : page;
    if (!project) return null;
    return { project, env: lasting.environment, path: route ? folder : "/", lasting };
  }
  if (b?.code !== "reveal_approval_required" || !route) return null;
  const m = ENVIRONMENT.exec(path);
  if (!m) return null;
  return { project: dec(route[1]), env: dec(m[1]), path: folder, keys: m[2] ? [dec(m[2])] : undefined };
}

let current: RevealAsk | null = null;
const listeners = new Set<() => void>();

/** A call to `path` answered 403 with `body`: keep its ask, when it's one. */
export function noteRevealAsk(status: number, path: string, body: unknown, page?: string) {
  if (status !== 403) return;
  const a = askOf(path, body, page);
  if (!a) return;
  current = a;
  listeners.forEach((l) => l());
}

export function dismissRevealAsk() {
  current = null;
  listeners.forEach((l) => l());
}

export function useRevealAsk(): RevealAsk | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => current,
    () => null,
  );
}
