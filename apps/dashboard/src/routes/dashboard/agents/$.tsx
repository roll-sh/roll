import { createFileRoute, useLocation } from "@tanstack/react-router";
import { useEffect, useSyncExternalStore } from "react";
import { AppShell } from "@/components/app-shell";
import { desktop } from "@/lib/desktop";
import { PanelLinks, useHostsPanel } from "@/lib/bots-panel";
import { AgentsPage } from "@/components/agents/agents-page";
import { SpaceSidebar } from "@/components/agents/space-sidebar";
import { anyones, showOwner, SPACE, viewFromPath } from "@/lib/agents-surface";
import { useAgentsOwner } from "@/lib/on-space";
import { pageHead } from "@/lib/head";
import { parseIntegrationsLink } from "@/lib/integrations-api";

const noSubscribe = () => () => {};

export const Route = createFileRoute("/dashboard/agents/$")({
  head: () => pageHead({ title: "Workspaces" }),
  component: function AgentsRoute() {
    const sp = Route.useSearch();
    const standalone = useSyncExternalStore(noSubscribe, () => desktop()?.window === "agents", () => false);
    // The dedicated window has no AppShell to host the live team and its chat panel.
    useHostsPanel(standalone && sp.demo === undefined);
    // An organisation's space opens on the organisation's agents. They're in the address, so what's opened from there is theirs too.
    const space = useAgentsOwner();
    const view = viewFromPath(useLocation({ select: (l) => l.pathname }));
    const asks = !standalone && !sp.owner && sp.demo === undefined && !!view && anyones(view);
    const owner = asks ? space.owner : undefined;
    useEffect(() => {
      if (owner) showOwner(owner, true);
    }, [owner]);
    const page = <AgentsPage standalone={standalone} demo={sp.demo !== undefined} wait={asks && space.wait} owner={sp.owner || owner} focus={sp.focus || undefined} integrations={parseIntegrationsLink(sp)} />;
    return standalone ? <PanelLinks.Provider value={true}>{page}</PanelLinks.Provider> : <AppShell crumb={SPACE} bleed ownHeader sidebar={<SpaceSidebar />}>{page}</AppShell>;
  },
});
