import { createFileRoute } from "@tanstack/react-router";
import { NosqlDatabase } from "@/components/nosql/database";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/nosql/$id")({
  head: () => pageHead({ title: "NoSQL" }),
  loader: () => prefetch("/v1/nosql", "/v1/nosql/databases"),
  component: function NosqlDatabasePage() {
    const { id } = Route.useParams();
    return <NosqlDatabase key={id} id={id} />;
  },
});
