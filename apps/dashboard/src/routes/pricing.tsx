import { createFileRoute } from "@tanstack/react-router";
import { MarketingFooter, MarketingHeader } from "@/components/marketing/chrome";
import { PricingPage } from "@/components/marketing/pricing/page";
import { siteRoute } from "@/lib/product-route";

export const Route = createFileRoute("/pricing")({
  ...siteRoute("/pricing"),
  component: () => (
    <>
      <MarketingHeader />
      <main className="flex-1"><PricingPage /></main>
      <MarketingFooter showInstall={false} />
    </>
  ),
});
