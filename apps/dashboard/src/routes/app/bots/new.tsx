import { createFileRoute } from "@tanstack/react-router";
import { NewBot } from "@/components/bots/new-bot";
import { pageHead } from "@/lib/head";

const str = (v: unknown) => (typeof v === "string" && v ? v : undefined);

/** Making a bot: a page with a test run beside the form (docs/code/bots.md §10.2.3). */
export const Route = createFileRoute("/app/bots/new")({
  validateSearch: (s: Record<string, unknown>) => ({ owner: str(s.owner), template: str(s.template) }),
  head: () => pageHead({ title: "New bot" }),
  component: function NewBotRoute() {
    const { owner, template } = Route.useSearch();
    return <NewBot owner={owner} template={template} />;
  },
});
