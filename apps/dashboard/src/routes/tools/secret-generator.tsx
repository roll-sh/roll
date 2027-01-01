import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { SecretPage } from "@/components/marketing/tools/secret-page";
import { toolRoute } from "@/lib/tools/route";

export const Route = createFileRoute("/tools/secret-generator")({
  ...toolRoute("secret-generator"),
  component: ToolPage,
});

function ToolPage() {
  return (
    <>
      <MarketingHeader />
      <main className="flex-1"><SecretPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  );
}
