import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { ConnectAgents } from "@/components/agents/connect";
import { pageHead } from "@/lib/head";

/** Approve a `roll agent login` (`?code=`), or add a machine. */
export const Route = createFileRoute("/dashboard/agents/connect")({
  head: () => pageHead({ title: "Connect a machine · Agents" }),
  component: function ConnectRoute() {
    const { code } = Route.useSearch();
    return (
      <AppShell crumb="Agents · connect">
        <ConnectAgents code={code?.toUpperCase() || undefined} />
      </AppShell>
    );
  },
});
