import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { McpPage } from "@/components/marketing/tools/mcp-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/mcp-config")({
  ...toolRoute("mcp-config"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><McpPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
