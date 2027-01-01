import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { LlmsPage } from "@/components/marketing/tools/llms-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/llms-txt")({
  ...toolRoute("llms-txt"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><LlmsPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
