import { createFileRoute } from "@tanstack/react-router";
import { Tasks } from "@/components/tasks/tasks";
import { pageHead } from "@/lib/head";
import { prefetchVia } from "@/lib/prefetch";

export const Route = createFileRoute("/dashboard/tasks")({
  head: () => pageHead({ title: "Tasks" }),
  loader: () => prefetchVia(() => import("@/lib/tasks-api"), (m) => m.prefetchTasks("/health")),
  component: Tasks,
});
