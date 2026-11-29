import { createFileRoute } from "@tanstack/react-router";
import { TestersPage } from "@/components/testers";
import { pageHead } from "@/lib/head";

/** Admins: whose addresses sign in while roll is tested, and the people added to test it. */
export const Route = createFileRoute("/dashboard/testers")({
  head: () => pageHead({ title: "Testers" }),
  component: TestersPage,
});
