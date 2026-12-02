import { createFileRoute } from "@tanstack/react-router";
import { QueuesOverview } from "@/components/queues/overview";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";

export const Route = createFileRoute("/dashboard/queues/")({
  head: () => pageHead({ title: "Queues" }),
  loader: () => prefetchVia(() => import("@/lib/queues-api"), (m) => m.prefetchQueues("/v1/queues/overview", "/v1/queues/rates?seconds=300", "/v1/queues/vhosts")),
  component: QueuesOverview,
});
