import { createFileRoute } from "@tanstack/react-router";
import { useSyncExternalStore } from "react";
import { AppShell } from "@/components/app-shell";
import { desktop } from "@/lib/desktop";
import { AgentsPage } from "@/components/agents/agents-page";
import { pageHead } from "@/lib/head";
import { parseIntegrationsLink } from "@/lib/integrations-api";

const noSubscribe = () => () => {};

export const Route = createFileRoute("/dashboard/agents/$")({
  head: () => pageHead({ title: "Agents" }),
  component: function AgentsRoute() {
    const sp = Route.useSearch();
    const standalone = useSyncExternalStore(noSubscribe, () => desktop()?.window === "agents", () => false);
    const page = <AgentsPage standalone={standalone} demo={sp.demo !== undefined} owner={sp.owner || undefined} focus={sp.focus || undefined} integrations={parseIntegrationsLink(sp)} />;
    return standalone ? page : <AppShell crumb="Agents" bleed ownHeader>{page}</AppShell>;
  },
});
