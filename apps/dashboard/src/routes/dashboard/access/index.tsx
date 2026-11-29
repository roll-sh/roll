import { createFileRoute } from "@tanstack/react-router";
import { AccessOverview } from "@/components/access/overview";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

/** MCP & access: connect a client, and every token and connection (docs/permissions.md). */
export const Route = createFileRoute("/dashboard/access/")({
  head: () => pageHead({ title: "MCP & access" }),
  loader: () => prefetch("/v1/access/tokens", "/v1/access", "/v1/access/checkup", "/v1/access/activity?days=7", "/v1/access/alerts?last=20", "/v1/access/clients", "/v1/mcp/upstreams"),
  component: AccessOverview,
});
