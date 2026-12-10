import { createFileRoute } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { BillingPage } from "@/components/billing/billing-page";
import { pageHead } from "@/lib/head";

/** The signed-in person's own billing, their "personal org" (docs/billing.md): Stripe's Checkout and portal come back here. */
export const Route = createFileRoute("/dashboard/settings/billing")({
  head: () => pageHead({ title: "Billing" }),
  component: function BillingRoute() {
    return (
      <AppShell crumb="Billing">
        <BillingPage owner="me" />
      </AppShell>
    );
  },
});
