import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { DockerfilePage } from "@/components/marketing/tools/dockerfile-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/dockerfile")({
  ...toolRoute("dockerfile"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><DockerfilePage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
