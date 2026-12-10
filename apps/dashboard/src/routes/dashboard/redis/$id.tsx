import { createFileRoute } from "@tanstack/react-router";
import { RedisDatabase } from "@/components/redis/database";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/redis/$id")({
  head: () => pageHead({ title: "Redis" }),
  loader: () => prefetch("/v1/redis", "/v1/redis/databases"),
  component: function RedisDatabasePage() {
    const { id } = Route.useParams();
    return <RedisDatabase key={id} id={id} />;
  },
});
