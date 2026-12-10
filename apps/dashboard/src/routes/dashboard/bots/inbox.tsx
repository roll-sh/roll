import { createFileRoute } from "@tanstack/react-router";
import { NeedsYou } from "@/components/bots/needs-you";
import { pageHead } from "@/lib/head";

/** Needs you: what bots wait on the viewer for, oldest first, answered in place (docs/code/bots.md §10.2.7). */
export const Route = createFileRoute("/dashboard/bots/inbox")({
  head: () => pageHead({ title: "Needs you" }),
  component: NeedsYou,
});
