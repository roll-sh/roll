import { createFileRoute } from "@tanstack/react-router";
import { BotPage } from "@/components/bots/bot-page";
import { pageHead } from "@/lib/head";

// The profile's groups a link may open (`?settings=advanced`); bot-settings.tsx has the same list.
const GROUPS = ["look", "work", "memory", "model", "pays", "access", "platform", "schedules", "team", "activity", "advanced"] as const;
type Group = (typeof GROUPS)[number];

/** A bot's teammate panel expanded to the window: the viewer's chat with it, its profile sliding in (docs/code/bots.md §10.2). */
export const Route = createFileRoute("/dashboard/bots/$owner/$handle/")({
  validateSearch: (s: Record<string, unknown>): { settings?: Group } => (GROUPS.includes(s.settings as Group) ? { settings: s.settings as Group } : {}),
  head: ({ params }) => pageHead({ title: `@${params.handle}` }),
  component: function BotRoute() {
    const { owner, handle } = Route.useParams();
    const { settings } = Route.useSearch();
    return <BotPage owner={owner} handle={handle} settings={settings} />;
  },
});
