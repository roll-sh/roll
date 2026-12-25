import { createFileRoute, redirect } from "@tanstack/react-router";

/** Its address before a queue host was a card's page: roll's MCP server still gives it. */
export const Route = createFileRoute("/dashboard/queues/queues/")({
  beforeLoad: async ({ search }) => {
    const { vhost } = search as { vhost?: unknown };
    throw redirect({ href: vhost ? (await import("@/components/resource/address")).openHref(`queue:${vhost}`, { place: "queues" }) : "/dashboard", replace: true });
  },
});
