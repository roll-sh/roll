import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CrawlersPage } from "@/components/marketing/tools/crawlers-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/ai-crawlers")({
  ...toolRoute("ai-crawlers"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><CrawlersPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
