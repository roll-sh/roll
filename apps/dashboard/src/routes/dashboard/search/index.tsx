import { createFileRoute } from "@tanstack/react-router";
import { SearchClusters } from "@/components/search/clusters";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/search/")({
  head: () => pageHead({ title: "Search" }),
  loader: () => prefetch("/v1/search", "/v1/search/clusters"),
  component: SearchClusters,
});
