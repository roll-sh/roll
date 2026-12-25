import { createFileRoute, redirect } from "@tanstack/react-router";

/** The address the Tasks this roll came with had before it was a card's page. */
export const Route = createFileRoute("/dashboard/tasks")({
  beforeLoad: async () => {
    throw redirect({ href: (await import("@/components/resource/address")).openHref("tasks:default"), replace: true });
  },
});
