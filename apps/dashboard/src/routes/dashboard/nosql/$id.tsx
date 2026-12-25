import { createFileRoute } from "@tanstack/react-router";
import { OldLink } from "@/components/resource/nosql/old-link";
import { pageHead } from "@/lib/head";

/** A NoSQL database's address before it was a card's page: roll's servers still hand it out, and links have a tab behind the `#`. */
export const Route = createFileRoute("/dashboard/nosql/$id")({
  head: () => pageHead({ title: "NoSQL" }),
  component: function NosqlDatabaseRoute() {
    const { id } = Route.useParams();
    return <OldLink key={id} id={id} />;
  },
});
