import { createFileRoute } from "@tanstack/react-router";
import { RedisDatabases } from "@/components/redis/databases";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

export const Route = createFileRoute("/dashboard/redis/")({
  head: () => pageHead({ title: "Redis" }),
  loader: () => prefetch("/v1/redis", "/v1/redis/databases"),
  component: RedisDatabases,
});
