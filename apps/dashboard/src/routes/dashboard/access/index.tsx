import { createFileRoute } from "@tanstack/react-router";
import { Connections } from "@/components/access/connections";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";
import { prefetch } from "@/lib/roll-api";

/** Connections: connect an agent, and everything connected to roll (docs/permissions.md). */
export const Route = createFileRoute("/dashboard/access/")({
  head: () => pageHead({ title: "Connections" }),
  loader: () => {
    // The token list's first page, by the path the page asks for (its client loads on demand).
    prefetchVia(() => import("@/lib/access-api"), (m) => prefetch(m.tokenListPath({ status: m.ACTIVE_TOKENS })));
    prefetch("/v1/access", "/v1/access/checkup", "/v1/access/activity?days=7", "/v1/access/alerts?last=20", "/v1/access/clients", "/v1/mcp/upstreams");
  },
  component: Connections,
});
