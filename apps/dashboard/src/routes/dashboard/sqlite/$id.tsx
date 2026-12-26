import { createFileRoute, redirect } from "@tanstack/react-router";

/** The address roll's MCP server gives a database: its page is wherever its card is. */
export const Route = createFileRoute("/dashboard/sqlite/$id")({
  beforeLoad: async ({ params }) => {
    throw redirect({ href: (await import("@/components/resource/address")).openHref(`sqlite:${params.id}`), replace: true });
  },
});
