import { createFileRoute } from "@tanstack/react-router";
import { Services } from "@/components/apps/services";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/dashboard/apps/")({
  head: () => pageHead({ title: "Services" }),
  component: Services,
});
