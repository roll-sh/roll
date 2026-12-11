import { createFileRoute } from "@tanstack/react-router";
import { PeoplePage } from "@/components/people";
import { pageHead } from "@/lib/head";

/** Admins and the operator's token: who can sign in, the people added, and inviting more. */
export const Route = createFileRoute("/dashboard/people")({
  head: () => pageHead({ title: "People" }),
  // `?yourself=1`: the operator's token signing in as the person who holds its owner (Sign in as yourself).
  validateSearch: (s: Record<string, unknown>): { yourself?: 1 } => (s.yourself === 1 || s.yourself === "1" ? { yourself: 1 } : {}),
  component: function People() {
    return <PeoplePage yourself={Route.useSearch().yourself === 1} />;
  },
});
