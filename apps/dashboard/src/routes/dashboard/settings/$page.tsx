import { createFileRoute, notFound } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { AppShell } from "@/components/app-shell";
import { pageHead } from "@/lib/head";

const BillingPage = lazy(() => import("@/components/billing/billing-page").then((m) => ({ default: m.BillingPage })));
const ProfilePage = lazy(() => import("@/components/bots/my-profile").then((m) => ({ default: m.ProfilePage })));

/**
 * The signed-in person's own settings pages, on one route so every page's first load carries one:
 * `billing` (their "personal org", docs/billing.md: Stripe's Checkout and portal come back here) and
 * `profile` (what their bots keep for them, docs/code/bots.md §7.9). Anything else is a 404.
 */
export const Route = createFileRoute("/dashboard/settings/$page")({
  beforeLoad: ({ params }) => {
    if (params.page !== "billing" && params.page !== "profile") throw notFound();
  },
  head: ({ params }) => pageHead({ title: params.page === "profile" ? "Your profile" : "Billing" }),
  component: function SettingsRoute() {
    const { page } = Route.useParams();
    return (
      <AppShell crumb={page === "profile" ? "Your profile" : "Billing"}>
        <Suspense fallback={null}>{page === "profile" ? <ProfilePage /> : <BillingPage owner="me" />}</Suspense>
      </AppShell>
    );
  },
});
