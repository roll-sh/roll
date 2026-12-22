import { createFileRoute } from "@tanstack/react-router";
import { Company } from "@/components/legal/company";
import { pageHead } from "@/lib/head";

export const Route = createFileRoute("/legal/")({
  head: () => pageHead({ title: "Company", description: "The company behind roll, how to reach it, and how to report something or complain." }),
  component: Company,
});
