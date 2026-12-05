import { createFileRoute } from "@tanstack/react-router";
import { SettingsPage } from "@/components/repo/manage";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { pageHead } from "@/lib/head";

/**
 * A repo's settings (general, landing, reviews, roll's reviewer, webhooks and CI, the audit log),
 * on the repo's own page for the people who may change it. The server can't know who's looking
 * (the session is the API host's), so the page decides in the browser; the API decides each change.
 */
export const Route = createFileRoute("/$owner/$repo/settings")({
  head: ({ match }) => (match.context.repo ? pageHead({ title: `Settings · ${match.context.repo.full_name}`, noindex: true }) : {}),
  component: function Settings() {
    const { repo } = Route.useRouteContext();
    return <SettingsPage repo={repo} />;
  },
  pendingComponent: () => <TableSkeleton rows={6} />,
});
