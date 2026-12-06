import { createFileRoute, redirect } from "@tanstack/react-router";

/** People's page was Testers: an old link lands on it. */
export const Route = createFileRoute("/dashboard/testers")({
  beforeLoad: () => {
    throw redirect({ to: "/dashboard/people", statusCode: 308 });
  },
});
