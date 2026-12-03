/**
 * "Request access" on a refusal (docs/members-v1-1.md, "A refusal offers it"): a 403 that carries
 * `request` names the elevation the project's policy would let the person ask for. Every product
 * API's refusal passes through `noteRefusal`; the sidebar shows the latest one with its link.
 */

import { useSyncExternalStore } from "react";

export interface ElevationOffer {
  project: string;
  role: "developer" | "admin";
  action: string;
  environments: string[] | null;
}

/** The offer a refusal's JSON carries, if it's a well-formed one. */
export function offerOf(body: unknown): ElevationOffer | null {
  const r = (body as { request?: Record<string, unknown> } | null)?.request;
  if (!r || typeof r.project !== "string" || !/^prj_[a-z0-9]+$/.test(r.project) || (r.role !== "developer" && r.role !== "admin") || typeof r.action !== "string") return null;
  const envs = Array.isArray(r.environments) ? r.environments.filter((e): e is string => typeof e === "string") : null;
  return { project: r.project, role: r.role, action: r.action, environments: envs?.length ? envs : null };
}

/** Where the offer opens: the project's Members tab with the request sheet filled in. */
export function offerHref(o: ElevationOffer): string {
  const q = new URLSearchParams({ elevate: o.role });
  if (o.environments?.[0]) q.set("env", o.environments[0]);
  return `/dashboard/projects/${o.project}/members?${q}`;
}

let current: ElevationOffer | null = null;
const listeners = new Set<() => void>();

/** A product API answered 403 with `body`: keep its offer, when it has one. */
export function noteRefusal(status: number, body: unknown) {
  if (status !== 403) return;
  const o = offerOf(body);
  if (!o) return;
  current = o;
  listeners.forEach((l) => l());
}

export function dismissOffer() {
  current = null;
  listeners.forEach((l) => l());
}

export function useElevationOffer(): ElevationOffer | null {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => current,
    () => null,
  );
}
