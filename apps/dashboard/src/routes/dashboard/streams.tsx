import { createFileRoute } from "@tanstack/react-router";
import { Streams } from "@/components/streams";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/streams")({
  head: () => pageHead({ title: "Streams" }),
  loader: () => prefetch("/v1/kafka", "/v1/streams"),
  component: Streams,
});
