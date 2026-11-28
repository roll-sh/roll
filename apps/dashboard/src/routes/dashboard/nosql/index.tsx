import { createFileRoute } from "@tanstack/react-router";
import { NosqlDatabases } from "@/components/nosql/databases";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/nosql/")({
  head: () => pageHead({ title: "NoSQL" }),
  loader: () => prefetch("/v1/nosql", "/v1/nosql/databases"),
  component: NosqlDatabases,
});
