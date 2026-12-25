import { createFileRoute, redirect } from "@tanstack/react-router";

/** Its address before a queue host was a card's page: roll's MCP server still gives it. */
export const Route = createFileRoute("/dashboard/queues/queues/$vhost/$name")({
  beforeLoad: async ({ params }) => {
    throw redirect({ href: (await import("@/components/resource/address")).openHref(`queue:${params.vhost}`, { place: "queues", item: params.name }), replace: true });
  },
});
