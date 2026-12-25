import { createFileRoute, redirect } from "@tanstack/react-router";

/** A stream's address before it was a card's page: roll's MCP server still gives it. */
export const Route = createFileRoute("/dashboard/streams")({
  beforeLoad: async ({ search }) => {
    const { stream } = search as { stream?: unknown };
    throw redirect({ href: stream ? (await import("@/components/resource/address")).openHref(`stream:${stream}`) : "/dashboard", replace: true });
  },
});
