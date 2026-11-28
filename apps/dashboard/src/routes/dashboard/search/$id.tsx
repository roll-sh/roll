import { createFileRoute } from "@tanstack/react-router";
import { SearchClusterPage } from "@/components/search/cluster";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/search/$id")({
  head: () => pageHead({ title: "Search" }),
  loader: () => prefetch("/v1/search", "/v1/search/clusters"),
  component: function SearchClusterRoute() {
    const { id } = Route.useParams();
    return <SearchClusterPage key={id} id={id} />;
  },
});
