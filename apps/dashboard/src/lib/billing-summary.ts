/**
 * The app's context's billing this month (docs/billing.md), for the sidebar's month meter and
 * Home's spend card: the person's own account in the personal context, the org's in an org's. One
 * read per context, shared by everything that shows it, read again when the context changes or a
 * billing page changes it (`refreshBilling`).
 *
 * Where billing isn't on (503 `billing_off`) or the viewer has no account of their own (the
 * operator), the state says so and those places fall back to the workspace's own estimate.
 */

import { useEffect, useSyncExternalStore } from "react";
import { useSession } from "./accounts-session";
import { billingApi, billingPage, type BillingOwner, type BillingSummary } from "./billing-api";
import { orgsState, useOrgs, type Scope } from "./org-scope";
import { ApiError } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";

export type ContextBilling =
  | { status: "loading" }
  /** Billing isn't set up on this server, or the viewer has no account here: show the estimate. */
  | { status: "none"; why: "off" | "no_account" }
  | { status: "error"; error: string }
  | { status: "ready"; summary: BillingSummary; href: string };

const cache = new Map<Scope, ContextBilling>();
const inflight = new Map<Scope, Promise<void>>();
const listeners = new Set<() => void>();
const LOADING: ContextBilling = { status: "loading" };

const emit = () => listeners.forEach((l) => l());

/** Whose account a context is: the person's own, or the org's (by its name, for the page's address). */
export function ownerOf(scope: Scope): BillingOwner {
  if (scope === "personal") return "me";
  const org = orgsState().orgs.find((o) => o.id === scope);
  return { org: org?.name ?? scope };
}

function load(scope: Scope): Promise<void> {
  const running = inflight.get(scope);
  if (running) return running;
  const owner = ownerOf(scope);
  const p = billingApi
    .summary(owner)
    .then(
      (summary): ContextBilling => ({ status: "ready", summary, href: billingPage(owner) }),
      (e): ContextBilling => {
        if (e instanceof ApiError && (e.code === "billing_off" || e.status === 503)) return { status: "none", why: "off" };
        // The operator (no person behind the request) has no account of their own.
        if (e instanceof ApiError && owner === "me" && (e.status === 400 || e.status === 401 || e.status === 403)) return { status: "none", why: "no_account" };
        return { status: "error", error: e instanceof Error ? e.message : String(e) };
      },
    )
    .then((next) => {
      cache.set(scope, next);
      emit();
    })
    .finally(() => inflight.delete(scope));
  inflight.set(scope, p);
  return p;
}

/** Read a context's billing again (after a cap or plan change): everything showing it follows. */
export function refreshBilling(scope?: Scope): Promise<void> {
  if (scope) return load(scope);
  return Promise.all([...cache.keys()].map(load)).then(() => undefined);
}

/** For tests. */
export function resetBilling() {
  cache.clear();
  inflight.clear();
  emit();
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => listeners.delete(l);
};

/** The selected context's billing, read once per context (and again on `refreshBilling`). */
export function useContextBilling(): ContextBilling {
  const { scope, status } = useOrgs();
  // An org's context waits for the org list (its name makes the address).
  return useBilling(scope === "personal" || status !== "loading" ? scope : null);
}

/** Whether a project's account is on Free, once that's known: the viewer's own, or an org's they're in. */
export function useOnFree({ owner }: Pick<WorkspaceProject, "owner">): boolean {
  const session = useSession();
  const { orgs } = useOrgs();
  const mine = session.status === "signed_in" && session.user?.id === owner;
  const billing = useBilling(mine ? "personal" : orgs.some((o) => o.id === owner) ? (owner as Scope) : null);
  return billing.status === "ready" && billing.summary.plan === "free";
}

function useBilling(scope: Scope | null): ContextBilling {
  const state = useSyncExternalStore(
    subscribe,
    () => (scope && cache.get(scope)) || LOADING,
    () => LOADING,
  );
  useEffect(() => {
    if (scope && !cache.has(scope)) void load(scope);
  }, [scope]);
  return state;
}
