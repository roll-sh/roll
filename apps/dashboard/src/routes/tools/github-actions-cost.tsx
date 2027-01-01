import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CostPage } from "@/components/marketing/tools/cost-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/github-actions-cost")({
  ...toolRoute("github-actions-cost"),
  component: ToolPage,
});

function ToolPage() {
  const { now } = Route.useLoaderData();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><CostPage now={now} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
