import { createFileRoute } from "@tanstack/react-router";
import { QueuesOverview } from "@/components/queues/overview";
import { pageHead } from "@/lib/head";
import { prefetchQueues } from "@/lib/queues-api";

export const Route = createFileRoute("/dashboard/queues/")({
  head: () => pageHead({ title: "Queues" }),
  loader: () => prefetchQueues("/v1/queues/overview", "/v1/queues/rates?seconds=300", "/v1/queues/vhosts"),
  component: QueuesOverview,
});
