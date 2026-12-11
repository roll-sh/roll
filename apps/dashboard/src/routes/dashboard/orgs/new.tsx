import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { NewOrg } from "@/components/orgs/new-org";
import { pageHead } from "@/lib/head";

/** Making an organisation (docs/orgs.md): from the account menu and the app's context switcher. */
export const Route = createFileRoute("/dashboard/orgs/new")({
  head: () => pageHead({ title: "New organisation" }),
  component: function NewOrgRoute() {
    return (
      <AppShell crumb="New organisation">
        <NewOrg />
      </AppShell>
    );
  },
});
