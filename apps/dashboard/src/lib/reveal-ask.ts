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

const ROUTE = /^\/v1\/secrets\/projects\/([^/?]+)\/environments\/([^/?]+)(?:\/secrets\/([^/?]+))?/;

/** The ask a refusal of `path` (with its query) answered `body` carries, if it's one. */
export function askOf(path: string, body: unknown): RevealAsk | null {
  const b = body as { code?: unknown; lasting?: unknown } | null;
  if (b?.code !== "reveal_approval_required" && b?.code !== "lasting_approval_required") return null;
  const m = ROUTE.exec(path);
  if (!m) return null;
  const dec = decodeURIComponent;
  const folder = new URLSearchParams(path.split("?")[1] ?? "").get("path") || "/";
  const lasting = b.code === "lasting_approval_required" && b.lasting && typeof b.lasting === "object" ? (b.lasting as Lasting) : undefined;
  if (b.code === "lasting_approval_required" && !lasting) return null;
  return { project: dec(m[1]), env: lasting?.environment ?? dec(m[2]), path: folder, keys: m[3] && !lasting ? [dec(m[3])] : undefined, lasting };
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
