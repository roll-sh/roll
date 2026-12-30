import { createFileRoute, notFound } from "@tanstack/react-router";
import { lazy, Suspense } from "react";
import { AppShell } from "@/components/app-shell";
import { pageHead } from "@/lib/head";

const BillingPage = lazy(() => import("@/components/billing/billing-page").then((m) => ({ default: m.BillingPage })));
const NotificationsPage = lazy(() => import("@/components/notifications/notifications-page").then((m) => ({ default: m.NotificationsPage })));

/**
 * An org's pages in the dashboard, on one route so every page's first load carries one:
 * `billing` (docs/billing.md): its members read the plan and this month; its owners and admins also
 * see the statements and change the plan and the cap. Stripe's Checkout and portal come back here.
 * `notifications` (docs/notifications.md): its members read what's wrong and turn their own email
 * off; its owners and admins say where it goes. Anything else is a 404.
 */
const PAGES = {
  billing: { title: "Billing", Page: BillingPage },
  notifications: { title: "Notifications", Page: NotificationsPage },
};
const pageOf = (page: string) => (Object.hasOwn(PAGES, page) ? PAGES[page as keyof typeof PAGES] : undefined);

export const Route = createFileRoute("/dashboard/orgs/$org/$page")({
  beforeLoad: ({ params }) => {
    if (!pageOf(params.page)) throw notFound();
  },
  head: ({ params }) => pageHead({ title: `${pageOf(params.page)?.title ?? "Not found"} · ${params.org}` }),
  component: function OrgPageRoute() {
    const { org, page } = Route.useParams();
    const { title, Page } = pageOf(page)!;
    return (
      <AppShell crumb={title}>
        <Suspense fallback={null}>
          <Page key={org} owner={{ org }} />
        </Suspense>
      </AppShell>
    );
  },
});
