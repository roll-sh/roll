import { createFileRoute } from "@tanstack/react-router";
import { OwnerSettings } from "@/components/bots/owner-settings";
import type { OwnerTab } from "@/lib/bots-tabs";
import { pageHead } from "@/lib/head";

/** Bots' settings for one owner: how they pay, the pool, the member's own part, seats, audit (docs/code/bots.md §3, §6). */
export const Route = createFileRoute("/dashboard/bots/settings")({
  validateSearch: (s: Record<string, unknown>): { owner?: string; tab?: OwnerTab } => ({
    owner: typeof s.owner === "string" && s.owner ? s.owner : undefined,
    tab: (["pay", "pool", "you", "seats", "audit"] satisfies OwnerTab[]).includes(s.tab as OwnerTab) ? (s.tab as OwnerTab) : undefined,
  }),
  head: () => pageHead({ title: "Bots' settings" }),
  component: function BotSettingsRoute() {
    const { owner, tab } = Route.useSearch();
    return <OwnerSettings owner={owner} tab={tab ?? "pay"} />;
  },
});
