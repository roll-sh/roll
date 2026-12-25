import { createFileRoute, redirect } from "@tanstack/react-router";

/** The address of a list that Home and ⌘K have now. */
export const Route = createFileRoute("/dashboard/queues/")({
  beforeLoad: () => {
    throw redirect({ href: "/dashboard", replace: true });
  },
});
