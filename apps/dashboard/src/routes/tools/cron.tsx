import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CronPage } from "@/components/marketing/tools/cron-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/cron")({
  ...toolRoute("cron"),
  component: ToolPage,
});

function ToolPage() {
  const { now } = Route.useLoaderData();
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><CronPage now={now} /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
