import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { Invites } from "@/components/workspace/invites";
import { pageHead } from "@/lib/head";

/**
 * Invites to projects and organisations waiting for the signed-in person; an invite's link
 * (`?token=` for a project's, `?org_invite=` for an org's) comes first.
 */
export const Route = createFileRoute("/dashboard/invites")({
  head: () => pageHead({ title: "Invites" }),
  component: function InvitesRoute() {
    const { token, org_invite } = Route.useSearch() as { token?: string; org_invite?: string };
    return (
      <AppShell crumb="Invites">
        <Invites token={typeof token === "string" ? token : undefined} orgToken={typeof org_invite === "string" ? org_invite : undefined} />
      </AppShell>
    );
  },
});
