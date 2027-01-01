import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { EnvPage } from "@/components/marketing/tools/env-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/env-checker")({
  ...toolRoute("env-checker"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><EnvPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
