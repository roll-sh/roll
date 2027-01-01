import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { CompareAll } from "@/components/marketing/compare/all";
import { siteRoute } from "@/lib/product-route";

/** roll beside everything it's compared with: start from what you use today. */
export const Route = createFileRoute("/compare/")({
  ...siteRoute("/compare"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><CompareAll /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
