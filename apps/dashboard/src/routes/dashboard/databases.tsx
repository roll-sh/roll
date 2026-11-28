import { createFileRoute } from "@tanstack/react-router";
import { Databases } from "@/components/databases";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/databases")({
  head: () => pageHead({ title: "Databases" }),
  loader: () => prefetch("/v1/health", "/v1/projects"),
  component: Databases,
});
