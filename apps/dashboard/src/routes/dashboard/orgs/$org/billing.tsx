import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { BillingPage } from "@/components/billing/billing-page";
import { pageHead } from "@/lib/head";

/**
 * An org's billing (docs/billing.md): its members read the plan and this month; its owners and
 * admins also see the statements and change the plan and the cap. Stripe's Checkout and portal
 * come back here.
 */
export const Route = createFileRoute("/dashboard/orgs/$org/billing")({
  head: ({ params }) => pageHead({ title: `Billing · ${params.org}` }),
  component: function OrgBillingRoute() {
    const { org } = Route.useParams();
    return (
      <AppShell crumb="Billing">
        <BillingPage key={org} owner={{ org }} />
      </AppShell>
    );
  },
});
