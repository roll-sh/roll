/**
 * Where "Your model access" (`me.tsx`) mounts: the header's agents control on every dashboard page,
 * and the agents surface (the full-window `/dashboard/agents` has no header). One of them shows it,
 * the first mounted, so it's never there twice. Its code loads the first time it opens, never with
 * a page: each host hands its own `import("./gateway/me")`, so the browser's list of what to preload
 * with it joins the one its module already has (here, every page would carry a list of its own).
 */

import { lazy, Suspense, useEffect, useRef, useState, useSyncExternalStore, type ComponentType, type LazyExoticComponent } from "react";
import type { GatewayApi } from "@/lib/agents-gateway-api";
import { AgentsLayer } from "../ui/layer";
import { openGatewayMe, useGatewayMe } from "./popup-state";

type Me = ComponentType<{ api: GatewayApi; agentsOwner: string | null }>;
export type LoadMe = () => Promise<{ default: Me }>;
let LazyMe: LazyExoticComponent<Me> | null = null;

const hosts: symbol[] = [];
const listeners = new Set<() => void>();
const changed = () => listeners.forEach((f) => f());
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));

/** `api`: the relay's gateway routes; `agentsOwner`: the owner the agents show (the Whole gateway switch is theirs); `load`: `() => import("./gateway/me")`. */
export function GatewayMeHost({ api, agentsOwner, load }: { api: GatewayApi | undefined; agentsOwner: string | null; load: LoadMe }) {
  const id = useRef(Symbol("gateway-me")).current;
  useEffect(() => {
    hosts.push(id);
    changed();
    return () => {
      hosts.splice(hosts.indexOf(id), 1);
      changed();
    };
  }, [id]);
  const first = useSyncExternalStore(subscribe, () => hosts[0] === id, () => false);
  const now = useGatewayMe();
  // `?model-access=<owner>` opens it: where a notification about one of its accounts leads
  // (docs/notifications.md). It leaves the address, so closing it is closing it.
  useEffect(() => {
    const at = new URL(window.location.href);
    if (!first || !at.searchParams.has("model-access")) return;
    openGatewayMe(at.searchParams.get("model-access") || undefined);
    at.searchParams.delete("model-access");
    window.history.replaceState(window.history.state, "", at);
  }, [first]);
  const [used, setUsed] = useState(false);
  useEffect(() => {
    if (now.open) setUsed(true);
  }, [now.open]);
  if (!first || !api || (!used && !now.open)) return null;
  LazyMe ??= lazy(load);
  return (
    <AgentsLayer>
      <Suspense fallback={null}>
        <LazyMe api={api} agentsOwner={agentsOwner} />
      </Suspense>
    </AgentsLayer>
  );
}
