import { createFileRoute, notFound } from "@tanstack/react-router";
import { lazy, Suspense, type ReactNode } from "react";
import { AppShell } from "@/components/app-shell";
import { pageHead } from "@/lib/head";

const BillingPage = lazy(() => import("@/components/billing/billing-page").then((m) => ({ default: m.BillingPage })));
const NotificationsPage = lazy(() => import("@/components/notifications/notifications-page").then((m) => ({ default: m.NotificationsPage })));
const ProfilePage = lazy(() => import("@/components/bots/my-profile").then((m) => ({ default: m.ProfilePage })));

/**
 * The signed-in person's own settings pages, on one route so every page's first load carries one:
 * `billing` (their "personal org", docs/billing.md: Stripe's Checkout and portal come back here),
 * `notifications` (what goes wrong in their own account and where it's told, docs/notifications.md) and
 * `profile` (what their bots keep for them, docs/code/bots.md §7.9). Anything else is a 404.
 */
const PAGES: Record<string, { title: string; page: ReactNode }> = {
  billing: { title: "Billing", page: <BillingPage owner="me" /> },
  notifications: { title: "Notifications", page: <NotificationsPage owner="me" /> },
  profile: { title: "Your profile", page: <ProfilePage /> },
};

export const Route = createFileRoute("/dashboard/settings/$page")({
  beforeLoad: ({ params }) => {
    if (!Object.hasOwn(PAGES, params.page)) throw notFound();
  },
  head: ({ params }) => pageHead({ title: PAGES[params.page]?.title }),
  component: function SettingsRoute() {
    const { title, page } = PAGES[Route.useParams().page];
    return (
      <AppShell crumb={title}>
        <Suspense fallback={null}>{page}</Suspense>
      </AppShell>
    );
  },
});
