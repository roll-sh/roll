import { createFileRoute, redirect } from "@tanstack/react-router";

/** A Postgres database's address before it was a card's page: roll's MCP server still reads it. */
export const Route = createFileRoute("/dashboard/databases")({
  beforeLoad: async ({ search }) => {
    const { project } = search as { project?: unknown };
    throw redirect({ href: project ? (await import("@/components/resource/address")).openHref(`postgres:${project}`) : "/dashboard", replace: true });
  },
});
