import { createFileRoute } from "@tanstack/react-router";
import { PeoplePage } from "@/components/people";
import { pageHead } from "@/lib/head";

/** Admins and the operator's token: who can sign in, the people added, and inviting more. */
export const Route = createFileRoute("/dashboard/people")({
  head: () => pageHead({ title: "People" }),
  component: PeoplePage,
});
