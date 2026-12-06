import { createFileRoute } from "@tanstack/react-router";
import { Exchanges } from "@/components/queues/exchanges";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/app/queues/exchanges")({
  head: () => pageHead({ title: "Exchanges · Queues" }),
  component: Exchanges,
});
