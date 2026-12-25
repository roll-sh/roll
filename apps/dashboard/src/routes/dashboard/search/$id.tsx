import { createFileRoute } from "@tanstack/react-router";
import { OldLink } from "@/components/resource/search/old-link";
import { pageHead } from "@/lib/head";

/** A search's address before it was a card's page: roll's servers still hand it out, and links have a tab behind the `#`. */
export const Route = createFileRoute("/dashboard/search/$id")({
  head: () => pageHead({ title: "Search" }),
  component: function SearchClusterRoute() {
    const { id } = Route.useParams();
    return <OldLink key={id} id={id} />;
  },
});
