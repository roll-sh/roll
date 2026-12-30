import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { NotificationsPage } from "@/components/notifications/notifications-page";
import { pageHead } from "@/lib/head";

/**
 * What goes wrong in an org and where it's told (docs/notifications.md): its members read it and
 * turn their own email off; its owners and admins say where it goes.
 */
export const Route = createFileRoute("/dashboard/orgs/$org/notifications")({
  head: ({ params }) => pageHead({ title: `Notifications · ${params.org}` }),
  component: function OrgNotificationsRoute() {
    const { org } = Route.useParams();
    return (
      <AppShell crumb="Notifications">
        <NotificationsPage key={org} owner={{ org }} />
      </AppShell>
    );
  },
});
