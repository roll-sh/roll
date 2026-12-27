import { createFileRoute } from "@tanstack/react-router";
import { ServerlessList } from "@/components/serverless-list";
import { pageHead } from "@/lib/head";
import { prefetch } from "@/lib/roll-api";

/** Every one of them, also those that can still be brought back: a canvas has only its project's. */
export const Route = createFileRoute("/dashboard/sqlite/")({
  head: () => pageHead({ title: "SQLite databases" }),
  loader: () => prefetch("/v1/info"),
  component: () => <ServerlessList kind="sqlite" />,
});
