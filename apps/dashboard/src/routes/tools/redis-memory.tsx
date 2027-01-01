import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { MemoryPage } from "@/components/marketing/tools/memory-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/redis-memory")({
  ...toolRoute("redis-memory"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><MemoryPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
