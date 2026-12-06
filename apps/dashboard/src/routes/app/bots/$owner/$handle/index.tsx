import { createFileRoute } from "@tanstack/react-router";
import { BotPage } from "@/components/bots/bot-page";
import type { BotPageTab } from "@/lib/bots-tabs";
import { pageHead } from "@/lib/head";

/** A bot as its members work with it: sessions, chat, instructions, memory, settings, audit (docs/code/bots.md §10.2.4). */
export const Route = createFileRoute("/app/bots/$owner/$handle/")({
  validateSearch: (s: Record<string, unknown>): { tab?: BotPageTab } => ({ tab: (["sessions", "chat", "instructions", "memory", "settings", "audit"] satisfies BotPageTab[]).includes(s.tab as BotPageTab) ? (s.tab as BotPageTab) : undefined }),
  head: ({ params }) => pageHead({ title: `@${params.handle}` }),
  component: function BotRoute() {
    const { owner, handle } = Route.useParams();
    const { tab } = Route.useSearch();
    return <BotPage owner={owner} handle={handle} tab={tab ?? "sessions"} />;
  },
});
