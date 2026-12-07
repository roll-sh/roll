import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { ConnectAgents } from "@/components/agents/connect";
import { pageHead } from "@/lib/head";

/** Approve a `roll agent login` (`?code=`) or a `roll ci runner login` (`&for=ci-runner`), or add
 *  a machine. */
export const Route = createFileRoute("/app/agents/connect")({
  head: () => pageHead({ title: "Connect a machine · Agents" }),
  component: function ConnectRoute() {
    const { code, for: what } = Route.useSearch();
    return (
      <AppShell crumb="Agents · connect">
        <ConnectAgents code={code?.toUpperCase() || undefined} kind={what === "ci-runner" ? "runner" : undefined} />
      </AppShell>
    );
  },
});
