import { createFileRoute } from "@tanstack/react-router";
import { BotsList } from "@/components/bots/bots-list";
import { pageHead } from "@/lib/head";

/** The bots the viewer can use, across their own and their orgs' (docs/code/bots.md §10.2.4). */
export const Route = createFileRoute("/app/bots/")({
  head: () => pageHead({ title: "Bots" }),
  component: BotsList,
});
