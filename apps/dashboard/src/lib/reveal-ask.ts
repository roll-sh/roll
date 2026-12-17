/**
 * "Ask to reveal" on a refusal (docs/secrets.md, "Approved reveals"): a reveal a person makes in an
 * environment that asks for approved reveals answers 403 `reveal_approval_required`, and a
 * registration there 403 `lasting_approval_required` (with `lasting`, the registration). Every
 * secrets call's refusal passes through `noteRevealAsk`, which keeps the latest such ask, filled
 * in from the request it refused; the secrets page offers to open it.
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
 * can come from any of the project's routes (syncs, identities, gateways, the backup schedule…):
 * its environment is the one the refusal names.
 */
export function askOf(path: string, body: unknown): RevealAsk | null {
  const b = body as { code?: unknown; lasting?: unknown } | null;
  const dec = decodeURIComponent;
  const project = PROJECT.exec(path);
  if (!project) return null;
  const folder = new URLSearchParams(path.split("?")[1] ?? "").get("path") || "/";
  if (b?.code === "lasting_approval_required") {
    if (!b.lasting || typeof b.lasting !== "object") return null;
    const lasting = b.lasting as Lasting;
    return { project: dec(project[1]), env: lasting.environment, path: folder, lasting };
  }
  if (b?.code !== "reveal_approval_required") return null;
  const m = ENVIRONMENT.exec(path);
  if (!m) return null;
  return { project: dec(project[1]), env: dec(m[1]), path: folder, keys: m[2] ? [dec(m[2])] : undefined };
}

let current: RevealAsk | null = null;
const listeners = new Set<() => void>();

/** A secrets call to `path` answered 403 with `body`: keep its ask, when it's one. */
export function noteRevealAsk(status: number, path: string, body: unknown) {
  if (status !== 403) return;
  const a = askOf(path, body);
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
