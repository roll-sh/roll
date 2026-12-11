import { createFileRoute } from "@tanstack/react-router";
import { useEffect } from "react";
import { openNewBot } from "@/components/bots/new-bot-open";
import { Home } from "@/components/workspace/home";
import { pageHead } from "@/lib/head";

const str = (v: unknown) => (typeof v === "string" && v ? v : undefined);

/** New bot from a link: the dialog over Home (docs/code/bots.md §10.2, screen 3); closing it leaves Home. */
export const Route = createFileRoute("/dashboard/bots/new")({
  validateSearch: (s: Record<string, unknown>): { owner?: string } => ({ owner: str(s.owner) }),
  head: () => pageHead({ title: "New bot" }),
  component: function NewBotRoute() {
    const { owner } = Route.useSearch();
    useEffect(() => openNewBot(owner), [owner]);
    return <Home />;
  },
});
