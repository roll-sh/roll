import { createFileRoute, redirect } from "@tanstack/react-router";

/** The address roll's MCP server still gives a database: its page is wherever its card is. */
export const Route = createFileRoute("/dashboard/redis/$id")({
  beforeLoad: async ({ params }) => {
    throw redirect({ href: (await import("@/components/resource/address")).openHref(`redis:${params.id}`), replace: true });
  },
});
