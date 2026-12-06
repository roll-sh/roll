import { createFileRoute } from "@tanstack/react-router";
import { Connections } from "@/components/queues/connections";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/app/queues/connections")({
  head: () => pageHead({ title: "Connections · Queues" }),
  component: Connections,
});
