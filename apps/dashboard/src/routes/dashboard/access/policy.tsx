import { createFileRoute } from "@tanstack/react-router";
import { AccessPolicy } from "@/components/access/policy-page";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

/** What holds for every token, who can do what, and companies' sign-in (docs/permissions.md, "Managing grants"): an admin's. */
export const Route = createFileRoute("/dashboard/access/policy")({
  head: () => pageHead({ title: "Rules for your team · Connections" }),
  loader: () => prefetch("/v1/access"),
  component: AccessPolicy,
});
