import { createFileRoute } from "@tanstack/react-router";
import { Tasks } from "@/components/tasks/tasks";
import { pageHead } from "@/lib/head";
import { prefetchTasks } from "@/lib/tasks-api";

export const Route = createFileRoute("/dashboard/tasks")({
  head: () => pageHead({ title: "Tasks" }),
  loader: () => prefetchTasks("/health"),
  component: Tasks,
});
